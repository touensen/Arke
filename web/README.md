# Arke in a browser

The first screen of [arke.page](https://arke.page) is the real Arke, built for browsers: GPUI has a
platform for the web. The files in it are made up and kept in memory, so visitors can delete, move
and undo as they like.

It is a system of its own, like Linux, and nothing of it is in the other builds: the code is behind
`#[cfg(target_family = "wasm")]`, and what has to change in other crates is only changed for this
build.

```sh
docker build -f web/Dockerfile --build-arg VERSION=0.15.0 --output <folder> .
```

This takes about 15 minutes. The website does it for each release by itself.

## Where things are

| | |
| --- | --- |
| `crates/app/src/web.rs`, `web/page.rs` | The start, and the functions the page calls |
| `crates/app/src/platform/web/` | The platform: file operations, Recycle Bin, clipboard, places, clock |
| `crates/core/src/told.rs` | Folder watches |
| `crates/ui/src/web_popup.rs` | Menus, each a canvas above the window's |
| `crates/remote/src/sftp_web.rs` | Stands in for SFTP: a page can't open connections of its own |
| `web/patches/` | Changes to other crates, on top of those in `third_party/` |
| `web/crates/` | Crates replaced as a whole: the standard library has time and threads here |
| `web/std/` | Parts of Rust's standard library, which has no files, threads and clock on the web |
| `web/worker.js` | One thread |

Besides that there are a few `cfg(target_family = "wasm")` in shared code, where a page has no other
programs or windows.

## When the check in CI fails

The job "web" compiles all of this, so a change that breaks it shows there. To run it on Linux:

```sh
bash web/prepare.sh /tmp/arke-web
bash web/cargo.sh /tmp/arke-web check -p arke-app --lib
```

- **A function is missing in `platform/web`:** the shared code asks the platform for something new.
  Without an answer in `unported.rs` it needs one there, which the web build then has too.
- **A patch does not fit:** the crate has a new version. Apply the patch to it, settle what does not
  fit, and write it again with `git diff`.
- **The toolchain is too old:** put a newer nightly into `web/toolchain`, and compare the files in
  `web/std` with those of its standard library (`library/std/src`): they are copies with changes.

The functions in `web/page.rs` are called by the website (`src/home/real/load.ts` there), which is
updated on its own: add functions, but don't rename or remove them.

## License

The files in `web/std` are from the Rust standard library, under the MIT license
([LICENSE-MIT](LICENSE-MIT)) or the Apache License 2.0. The rest is Arke's (see [LICENSE](../LICENSE)); the patches are under the license of the
crate they change.
