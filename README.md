# fastdu

Rust port of ncdu 2.9.2 with the same ncurses UI and import/export formats.
Scans directories using all CPU cores by default.

## Build

```sh
cargo build --release
```

## Usage

```sh
./target/release/fastdu [path]
```

`-t N` overrides the thread count, `-t 1` uses one thread.
