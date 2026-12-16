# Building the host

How Mestra builds `mestra-remote.exe` (Windows x64). The program is the same without Mestra's key or signature, but a screen only trusts a host
that holds Mestra's key, and Mestra only installs one it has signed.

## What it takes

The versions are those of Mestra's build machine (Windows Server 2022).

- Visual Studio Build Tools 2022 (17.14) with the C++ workload (`Microsoft.VisualStudio.Workload.VCTools`) and the Windows 11 SDK 22621
- Git 2.47.1, also used by cargo to fetch crates. Turn long paths on in Windows and with `git config --system core.longpaths true`
- Rust 1.75.0 for `x86_64-pc-windows-msvc`, through rustup
- LLVM 15.0.6, NASM 2.16.03 and Python 3.12.8, all on the `PATH`
- vcpkg at commit `9e593bb18ea69cc5095e012465dcd675a822ed0d`, then `bootstrap-vcpkg.bat -disableMetrics`

## Steps

In PowerShell, from the top of this repository, with your own folders in the first two lines:

```powershell
$env:VCPKG_ROOT = 'C:\vcpkg'
$env:LIBCLANG_PATH = 'C:\Program Files\LLVM\bin'
$env:VCPKG_DEFAULT_TRIPLET = $env:VCPKG_DEFAULT_HOST_TRIPLET = 'x64-windows-static'
$here = "$((Get-Location).Path)\rustdesk"
& "$env:VCPKG_ROOT\vcpkg.exe" install aom:x64-windows-static libjpeg-turbo:x64-windows-static opus:x64-windows-static `
    libvpx:x64-windows-static libyuv:x64-windows-static --clean-after-build `
    "--overlay-ports=$here\res\vcpkg" "--overlay-triplets=$here\res\vcpkg-triplets"
cd rustdesk          # only now: from inside it vcpkg would read vcpkg.json, which lists more
rustup toolchain install 1.75.0 --profile minimal --no-self-update
python res\inline-sciter.py
cargo +1.75.0 build --release --locked --features inline
```

The program is `target\release\mestra-remote.exe`. `Cargo.lock` names every crate, with the exact commit of each one that comes from git.

## The key

The public key the host trusts is fixed when it is built. A released version has it in `rustdesk/.cargo/config.toml`, which cargo reads by
itself. To run a host of your own, put your own key there (base64url of 32 bytes, no padding). A host built with no key takes no config and
so no session.

## The commit

A build from a checkout says `uncommitted`. Mestra builds from `git archive` of the tagged commit, with one file added,
`rustdesk/mestra-build-commit`, which holds that commit's 40 hex digits. Everything else is as tagged. Mestra signs the program after it is built.

## The licence texts

`rustdesk/THIRD-PARTY-LICENCES.txt` is made from the crates and from `tools/native-licences`. After a change to either, make it again, and
check it against a build with the last two arguments:

```powershell
cargo metadata --locked --filter-platform x86_64-pc-windows-msvc --format-version 1 | Out-File -Encoding utf8 meta.json
python ..\tools\gen-third-party-licences.py meta.json THIRD-PARTY-LICENCES.txt `
    "$env:VCPKG_ROOT\installed\x64-windows-static\share" target\release\build
```

It fails, and writes nothing, when a crate or a linked library has no licence text, or when the build has a library or a text it doesn't know.
