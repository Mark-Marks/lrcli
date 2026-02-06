# lrcli

A simple CLI to fetch and save lyrics for your music library from [lrclib](https://lrclib.net).<br>
Currently only supports mp3, m4a & flac, as that's what the [audiotags](https://lib.rs/crates/audiotags) crate supports.

## Usage

```
lrcli <path> [max_concurrent_downloads = 2]
```

A path can either be a direct file path or a path to a recursively traversed directory with music.<br>
In any case, lyrics, if found, will be downloaded and saved in the same place and with the same name as the song file but with a `.lrc` extension.<br>
Synced lyrics are prioritized over plain lyrics, and there's currently no option to force one or another.

Max concurrent downloads specifies the maximum number of songs that are processed at the same time. It defaults to 2.

There's no retrying logic built in, however it will only download lyrics if there are none present. The check is skipped if a direct file path is provided.

All songs must have track name, artist name, album name and duration metadata, otherwise they'll be skipped.

## Building

Clone the repository and run `cargo build --release`.
