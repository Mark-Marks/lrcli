use anyhow::anyhow;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Uri, body::Bytes, header::HeaderValue};
use hyper_rustls::HttpsConnector;
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde::{self, Deserialize, Serialize};
use std::{
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, atomic::AtomicUsize},
};
use tokio::{fs, sync::Semaphore};
use url_escape::encode_fragment as url_encode;

type HttpsClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let root_path: PathBuf = env::args()
        .nth(1)
        .expect("Usage: lrcli <path> [max_concurrent_downloads = 2]")
        .try_into()?;
    let max_concurrent_downloads: usize = env::args()
        .nth(2)
        .unwrap_or(String::from("2"))
        .parse()
        .expect("Usage: lrcli <path> [max_concurrent_downloads = 2]");

    let root_metadata = fs::metadata(&root_path).await?;
    let mut files: Vec<PathBuf> = Vec::new();
    if root_metadata.is_file() {
        files.push(root_path);
    } else if root_metadata.is_dir() {
        let mut stack = vec![root_path];

        while let Some(path) = stack.pop() {
            let metadata = fs::metadata(&path).await?;
            if metadata.is_dir() {
                let mut dir = fs::read_dir(&path).await?;
                while let Some(entry) = dir.next_entry().await? {
                    stack.push(entry.path());
                }
            } else if metadata.is_file() {
                let extension = path
                    .extension()
                    .unwrap_or(&OsStr::new(""))
                    .to_str()
                    .unwrap_or("");
                if extension == "mp3" || extension == "flac" {
                    let stem = match path.file_stem().and_then(|stem| stem.to_str()) {
                        Some(v) => v,
                        None => continue,
                    };
                    let parent = path.parent().unwrap_or(&Path::new(""));
                    let lyrics_path = parent.join(format!("{}.lrc", stem));

                    if let Ok(exists) = fs::try_exists(lyrics_path).await
                        && exists
                    {
                        continue;
                    }

                    files.push(path);
                }
            }
        }
    }

    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_webpki_roots()
        .https_only()
        .enable_http2()
        .build();
    let client: HttpsClient = Client::builder(TokioExecutor::new()).build(connector);

    let total_songs = files.len();
    let succeeded = Arc::new(AtomicUsize::new(0));
    println!("Started pulling lyrics for {} songs.", total_songs);
    let semaphore = Arc::new(Semaphore::new(max_concurrent_downloads));
    let mut handles = Vec::new();
    for (position, path) in files.into_iter().enumerate() {
        let permit = semaphore.clone().acquire_owned().await?;
        let client = client.clone();
        let position = position + 1;
        let succeeded = succeeded.clone();

        let handle = tokio::spawn(async move {
            match download_lyrics(position, total_songs, &path, client).await {
                Ok(_) => {
                    succeeded.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Err(e) => eprintln!(
                    "Encountered an error downloading lyrics for {}:\n{:#?}",
                    path.display(),
                    e
                ),
            }

            drop(permit);
        });

        handles.push(handle);
    }

    for handle in handles {
        handle.await?;
    }

    let n_succeeded = succeeded.load(std::sync::atomic::Ordering::Relaxed);
    println!(
        "Successfully downloading lyrics for {} songs, {}/{} failed.",
        n_succeeded,
        total_songs - n_succeeded,
        total_songs
    );

    Ok(())
}

async fn download_lyrics(
    position: usize,
    total_songs: usize,
    path: &PathBuf,
    client: HttpsClient,
) -> anyhow::Result<()> {
    let stem = match path.file_stem().and_then(|stem| stem.to_str()) {
        Some(v) => v,
        None => return Err(anyhow!("Couldn't get stem")),
    };

    let tag = audiotags::Tag::new().read_from_path(&path)?;
    let track_name = tag.title();
    let artist_name = tag.artist();
    let album_name = tag.album().and_then(|album| Some(album.title));
    let duration = tag.duration().and_then(|duration| Some(duration.round()));

    if track_name.is_none() || artist_name.is_none() || album_name.is_none() || duration.is_none() {
        return Err(anyhow!(
            "Couldn't get sufficient metadata from {} ({}/{})",
            path.display(),
            position,
            total_songs
        ));
    }

    println!(
        "Pulling lyrics for {} - {} ({}/{})...",
        artist_name.unwrap(),
        track_name.unwrap(),
        position,
        total_songs,
    );
    let url = format!(
        "https://lrclib.net/api/get?track_name={}&artist_name={}&album_name={}&duration={}",
        url_encode(track_name.unwrap()),
        url_encode(artist_name.unwrap()),
        url_encode(album_name.unwrap()),
        duration.unwrap()
    );

    let version = env!("CARGO_PKG_VERSION");
    let mut request = Request::default();
    *request.uri_mut() = Uri::from_str(&*url)?;
    request.headers_mut().insert(
        hyper::header::USER_AGENT,
        HeaderValue::from_str(&*format!(
            "LRCLI v{} (https://github.com/Mark-Marks/lrcli)",
            version
        ))?,
    );
    let res = client.request(request).await?;

    let (parts, body) = res.into_parts();
    let bytes = body.collect().await?.to_bytes();

    if !parts.status.is_success() {
        let body_str = String::from_utf8(bytes.to_vec());
        if let Ok(str) = body_str {
            return Err(anyhow!("Failed to get lyrics: {}", str));
        } else {
            return Err(anyhow!("Failed to get lyrics: {:#?}", bytes));
        }
    }

    let lrclib_response = serde_json::from_slice::<RawResponse>(&bytes)?;
    let response = Response::from_raw_response(lrclib_response);

    let lyrics = match response {
        Response::SyncedLyrics(lyrics) => lyrics,
        Response::UnsyncedLyrics(lyrics) => lyrics,
        Response::None => {
            return Err(anyhow!("Failed to get lyrics, none found"));
        }
        _ => return Ok(()),
    };

    let parent = path.parent().unwrap_or(&Path::new(""));
    let lyrics_path = parent.join(format!("{}.lrc", stem));
    fs::write(lyrics_path, lyrics).await?;
    println!(
        "Saved lyrics for {} - {} ({}/{}).",
        artist_name.unwrap(),
        track_name.unwrap(),
        position,
        total_songs
    );

    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RawResponse {
    pub plain_lyrics: Option<String>,
    pub synced_lyrics: Option<String>,
    instrumental: bool,
    lang: Option<String>,
    isrc: Option<String>,
    spotify_id: Option<String>,
    name: Option<String>,
    album_name: Option<String>,
    artist_name: Option<String>,
    release_date: Option<String>,
    duration: Option<f64>,
}

#[derive(Serialize)]
#[serde(tag = "type", content = "lyrics")]
enum Response {
    SyncedLyrics(String),
    UnsyncedLyrics(String),
    IsInstrumental,
    None,
}

impl Response {
    pub fn from_raw_response(lrclib_response: RawResponse) -> Response {
        match lrclib_response.synced_lyrics {
            Some(synced_lyrics) => Response::SyncedLyrics(synced_lyrics),
            None => match lrclib_response.plain_lyrics {
                Some(unsynced_lyrics) => Response::UnsyncedLyrics(unsynced_lyrics),
                None => {
                    if lrclib_response.instrumental {
                        Response::IsInstrumental
                    } else {
                        Response::None
                    }
                }
            },
        }
    }
}
