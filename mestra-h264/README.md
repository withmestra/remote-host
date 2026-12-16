# mestra-h264

H.264 encoder for the Mestra Remote host: the hardware encoder Windows Media Foundation offers, when to offer H.264 to
viewers and when to give up on it, and a pure-Rust fake. AGPL-3.0-or-later. Design: `docs/design.md`.
RustDesk's side of the seam is `rustdesk/libs/scrap/src/common/h264.rs`.

Builds on Rust 1.75 like the host. `Cargo.lock` here holds the same versions as `rustdesk/Cargo.lock`; keep them together.

    cargo +1.75 test                                                              # anywhere
    cd ../rustdesk && cargo +1.75 check -p mestra-h264 --target x86_64-pc-windows-msvc   # the Media Foundation code compiles

On a Windows machine the host itself is the test tool: `mestra-remote.exe --check-h264` (`../docs/h264-on-the-pc.md`).
`examples/encode_demo.rs` writes a `.h264` file to look at.
