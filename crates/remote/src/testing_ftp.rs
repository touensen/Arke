// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A small FTP server for tests: plain FTP on 127.0.0.1 over a folder, passive mode, with the
//! listing layouts, name encodings and misbehaviours the client has to cope with.

#![expect(
    clippy::unwrap_used,
    clippy::struct_excessive_bools,
    reason = "test support: a failure should stop the test; the options are independent switches"
)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use crate::testing::{PASSWORD, USER};

/// How folders are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListFormat {
    /// MLST and MLSD (FEAT says so).
    #[default]
    Mlsd,
    /// `ls -l` lines in LIST.
    Unix,
    /// DOS-style lines in LIST.
    Dos,
}

/// What a hostile server does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hostile {
    /// PASV announces another host (needs `no_epsv`).
    PasvElsewhere,
    /// The passive port is 0.
    BadPasv,
    /// Listings with names that are paths, and names with a line break in them.
    EvilNames,
    /// A greeting of a megabyte without a line end.
    HugeReply,
    /// A greeting that never ends.
    EndlessReply,
    /// A listing far larger than the client reads.
    HugeListing,
}

/// What the server says when a connection is made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Greeting {
    /// `220 test server ready`, then USER and PASS.
    #[default]
    Normal,
    /// A greeting of several lines (`220-` ... `220 `), then USER and PASS.
    Multiline,
    /// `230 Ready!` at once: nobody has to sign in, USER and PASS are not asked for.
    SignedIn,
}

/// How MLST answers for an item that is not there (only with [`ListFormat::Mlsd`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MlstMissing {
    /// `501`, as a server that takes the name for a bad argument does.
    Syntax,
    /// `250` with the entries of the folder the item would be in, as a server that lists the
    /// folder for any name does.
    ParentListing,
    /// `250` with no line of facts at all.
    Empty,
}

/// How a [`serve_ftp`] server behaves.
#[derive(Clone, Default)]
pub struct FtpOptions {
    /// What it says on connecting.
    pub greeting: Greeting,
    /// How MLST answers for an item that is not there; `550` when `None`.
    pub mlst_missing: Option<MlstMissing>,
    /// How folders are listed.
    pub format: ListFormat,
    /// EPSV is an unknown command.
    pub no_epsv: bool,
    /// SIZE is not implemented.
    pub no_size: bool,
    /// Names are in this encoding on the wire (and UTF-8 is not offered); FEAT says `GBK` when
    /// it is that.
    pub encoding: Option<&'static encoding_rs::Encoding>,
    /// SIZE refuses a name with a `/` in it, and takes a bare one from the folder CWD went to
    /// (#2722).
    pub size_bare_only: bool,
    /// After the go-ahead of a transfer, nothing more happens on the data connection.
    pub stall_data: bool,
    /// Downloads go out slowly (4 KiB, 20 ms apart).
    pub slow: bool,
    /// A link `shortcut` to `docs` in the root.
    pub link: bool,
    /// `anonymous` signs in with any password (the account is not asked for).
    pub anonymous: bool,
    /// RNTO onto a name that is taken is refused.
    pub no_overwrite: bool,
    /// FEAT offers MDTM, which answers this (UTC) for every file; without it, MDTM answers all the
    /// same but isn't offered.
    pub mdtm: Option<&'static str>,
    /// How it misbehaves, if it does.
    pub hostile: Option<Hostile>,
    /// A listing asked for by path answers with the folder itself (#2467); one without a path
    /// lists the folder the client is in.
    pub list_self: bool,
    /// FEAT offers MFMT, which dates the file.
    pub mfmt: bool,
    /// Uploads are read a megabyte at a time, with a pause after each (#2927).
    pub pauses: bool,
    /// Uploads lose their first block, and end as if nothing was wrong.
    pub loses_data: bool,
}

/// A running server.
pub struct FtpHandle {
    /// Where it listens.
    pub port: u16,
    controls: Arc<Mutex<Vec<TcpStream>>>,
    commands: Arc<Mutex<Vec<String>>>,
}

impl FtpHandle {
    /// Closes every control connection now, as a restart or a firewall does.
    pub fn drop_connections(&self) {
        for stream in self.controls.lock().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// The commands received so far, in order (the password is not kept).
    pub fn commands(&self) -> Vec<String> {
        self.commands.lock().clone()
    }
}

/// Serves `root` as an FTP server on 127.0.0.1, signing in as [`USER`] with [`PASSWORD`]. Serves
/// until the process exits.
pub fn serve_ftp(root: PathBuf, options: FtpOptions) -> FtpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let controls = Arc::new(Mutex::new(Vec::new()));
    let commands = Arc::new(Mutex::new(Vec::new()));
    let (kept, log) = (Arc::clone(&controls), Arc::clone(&commands));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            kept.lock().push(stream.try_clone().unwrap());
            let (root, options, log) = (root.clone(), options.clone(), Arc::clone(&log));
            std::thread::spawn(move || {
                let _ = connection(stream, &root, &options, &log);
            });
        }
    });
    FtpHandle {
        port,
        controls,
        commands,
    }
}

struct Conn<'a> {
    out: TcpStream,
    root: &'a Path,
    options: &'a FtpOptions,
    passive: Option<TcpListener>,
    user: Option<String>,
    signed_in: bool,
    rename_from: Option<PathBuf>,
    /// The folder CWD went to, as the client named it.
    cwd: String,
}

fn connection(
    stream: TcpStream,
    root: &Path,
    options: &FtpOptions,
    log: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut conn = Conn {
        out: stream,
        root,
        options,
        passive: None,
        user: None,
        signed_in: false,
        rename_from: None,
        cwd: String::new(),
    };
    match options.hostile {
        Some(Hostile::HugeReply) => {
            conn.out.write_all(&vec![b'A'; 1 << 20])?;
            std::thread::sleep(Duration::from_secs(5));
            return Ok(());
        }
        Some(Hostile::EndlessReply) => {
            conn.out.write_all(b"220-hello\r\n")?;
            for _ in 0..100_000 {
                conn.out.write_all(b"still talking\r\n")?;
            }
            return Ok(());
        }
        _ => {}
    }
    match options.greeting {
        Greeting::Normal => conn.say("220 test server ready")?,
        Greeting::Multiline => conn.say("220-test server\r\n a line in between\r\n220 ready")?,
        Greeting::SignedIn => {
            conn.signed_in = true;
            conn.say("230 Ready!")?;
        }
    }
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        while matches!(line.last(), Some(b'\r' | b'\n')) {
            line.pop();
        }
        let split = line.iter().position(|b| *b == b' ');
        let (verb, arg) = match split {
            Some(at) => (&line[..at], &line[at + 1..]),
            None => (&line[..], &line[line.len()..]),
        };
        let verb = String::from_utf8_lossy(verb).to_ascii_uppercase();
        log.lock().push(if verb == "PASS" {
            "PASS ***".to_owned()
        } else {
            String::from_utf8_lossy(&line).into_owned()
        });
        if !conn.handle(&verb, arg)? {
            return Ok(());
        }
    }
}

impl Conn<'_> {
    fn say(&mut self, text: &str) -> std::io::Result<()> {
        self.out.write_all(text.as_bytes())?;
        self.out.write_all(b"\r\n")
    }

    /// What the client sent as a name, as text.
    fn decode(&self, bytes: &[u8]) -> String {
        if let Some(encoding) = self.options.encoding {
            encoding.decode_without_bom_handling(bytes).0.into_owned()
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }

    /// A name as the client is to read it.
    fn wire_name(&self, name: &str) -> Vec<u8> {
        if let Some(encoding) = self.options.encoding {
            encoding.encode(name).0.into_owned()
        } else {
            name.as_bytes().to_vec()
        }
    }

    /// The file a path of the server is; a relative one is in the folder CWD went to.
    fn local(&self, path: &str) -> PathBuf {
        let full = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("{}/{path}", self.cwd)
        };
        let mut parts: Vec<&str> = full
            .split('/')
            .filter(|part| !part.is_empty() && *part != "..")
            .collect();
        if self.options.link && parts.first() == Some(&"shortcut") {
            parts[0] = "docs";
        }
        let mut out = self.root.to_path_buf();
        out.extend(parts);
        out
    }

    fn listen(&mut self) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        self.passive = Some(listener);
        port
    }

    /// One line of a listing.
    fn line(&self, name: &str, kind: char, size: u64) -> Vec<u8> {
        let mut line = match (self.options.format, kind) {
            (ListFormat::Mlsd, 'd') => b"type=dir;modify=20240115154500; ".to_vec(),
            (ListFormat::Mlsd, 'l') => b"type=OS.unix=slink:/docs;modify=20240115154500; ".to_vec(),
            (ListFormat::Mlsd, _) => {
                format!("type=file;size={size};modify=20240115154500; ").into_bytes()
            }
            (ListFormat::Unix, 'd') => {
                b"drwxr-xr-x   2 ftp ftp         4096 Jan 15  2024 ".to_vec()
            }
            (ListFormat::Unix, 'l') => {
                b"lrwxrwxrwx   1 ftp ftp            4 Jan 15  2024 ".to_vec()
            }
            (ListFormat::Unix, _) => {
                format!("-rw-r--r--   1 ftp ftp {size:>12} Jan 15  2024 ").into_bytes()
            }
            (ListFormat::Dos, 'd' | 'l') => b"01-15-24  03:45PM       <DIR>          ".to_vec(),
            (ListFormat::Dos, _) => format!("01-15-2024  03:45PM {size:>12} ").into_bytes(),
        };
        line.extend(self.wire_name(name));
        if kind == 'l' && self.options.format == ListFormat::Unix {
            line.extend_from_slice(b" -> /docs");
        }
        line.extend_from_slice(b"\r\n");
        line
    }

    /// The listing of `dir`, in the server's format.
    fn listing(&self, dir: &Path, is_root: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if self.options.format == ListFormat::Mlsd {
            out.extend_from_slice(b"type=cdir;modify=20240115154500; .\r\n");
            out.extend_from_slice(b"type=pdir;modify=20240115154500; ..\r\n");
        }
        let mut names: Vec<(String, std::fs::Metadata)> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|item| {
                (
                    item.file_name().to_string_lossy().into_owned(),
                    item.metadata().unwrap(),
                )
            })
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, meta) in names {
            let kind = if meta.is_dir() { 'd' } else { 'f' };
            out.extend(self.line(&name, kind, meta.len()));
        }
        if self.options.link && is_root {
            out.extend(self.line("shortcut", 'l', 0));
        }
        match self.options.hostile {
            Some(Hostile::EvilNames) => {
                for name in [
                    "../../evil.txt",
                    "sub/inner.txt",
                    "..",
                    ".",
                    "ev\ril.txt",
                    "ok.txt",
                ] {
                    out.extend(self.line(name, 'f', 1));
                }
            }
            Some(Hostile::HugeListing) => {
                for n in 0..100_000 {
                    out.extend(self.line(&format!("file {n}"), 'f', 1));
                }
            }
            _ => {}
        }
        out
    }

    /// Sends `body` on the data connection, between the go-ahead and the end.
    fn send_data(&mut self, body: &[u8]) -> std::io::Result<()> {
        let Some(listener) = self.passive.take() else {
            return self.say("425 Use PASV or EPSV first.");
        };
        let (mut data, _) = listener.accept()?;
        self.say("150 Opening data connection")?;
        if self.options.stall_data {
            std::thread::sleep(Duration::from_secs(20));
            return Ok(());
        }
        for chunk in body.chunks(4096) {
            if data.write_all(chunk).is_err() {
                return self.say("426 Connection closed; transfer aborted.");
            }
            if self.options.slow {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = data.shutdown(Shutdown::Both);
        self.say("226 Transfer complete")
    }

    fn store(&mut self, path: &Path) -> std::io::Result<()> {
        let Some(listener) = self.passive.take() else {
            return self.say("425 Use PASV or EPSV first.");
        };
        let (mut data, _) = listener.accept()?;
        let Ok(mut file) = std::fs::File::create(path) else {
            return self.say("553 Could not create file.");
        };
        self.say("150 Ok to send data")?;
        if self.options.stall_data {
            std::thread::sleep(Duration::from_secs(20));
            return Ok(());
        }
        let mut buf = [0u8; 4096];
        if self.options.loses_data {
            data.read_exact(&mut buf)?;
        }
        let mut before_pause = 1 << 20;
        // Written as it arrives, so an upload cut off leaves what came.
        while let Ok(n) = data.read(&mut buf) {
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            if self.options.pauses {
                if n >= before_pause {
                    std::thread::sleep(Duration::from_millis(350));
                    before_pause = 1 << 20;
                } else {
                    before_pause -= n;
                }
            }
        }
        self.say("226 Transfer complete")
    }

    /// Answers one command; `false` when the client is gone.
    fn handle(&mut self, verb: &str, arg: &[u8]) -> std::io::Result<bool> {
        let name = self.decode(arg);
        let path = self.local(&name);
        match verb {
            "USER" => {
                self.user = Some(name);
                self.say("331 Password required")?;
            }
            "PASS" => {
                let ok = match self.user.as_deref() {
                    Some("anonymous") if self.options.anonymous => true,
                    Some(USER) => name == PASSWORD,
                    _ => false,
                };
                self.signed_in = ok;
                self.say(if ok {
                    "230 Logged in"
                } else {
                    "530 Login incorrect."
                })?;
            }
            "QUIT" => {
                self.say("221 Bye")?;
                return Ok(false);
            }
            _ if !self.signed_in => self.say("530 Please login with USER and PASS.")?,
            "FEAT" => {
                let mut text = String::from("211-Features:\r\n");
                if self.options.format == ListFormat::Mlsd {
                    text.push_str(" MLST type*;size*;modify*;\r\n");
                }
                if self.options.encoding.is_none() {
                    text.push_str(" UTF8\r\n");
                } else if self.options.encoding == Some(encoding_rs::GBK) {
                    text.push_str(" GBK\r\n");
                }
                if self.options.mdtm.is_some() {
                    text.push_str(" MDTM\r\n");
                }
                if self.options.mfmt {
                    text.push_str(" MFMT\r\n");
                }
                text.push_str(" SIZE\r\n211 End");
                self.say(&text)?;
            }
            "OPTS" if self.options.encoding.is_none() && name.eq_ignore_ascii_case("UTF8 ON") => {
                self.say("200 UTF8 set to on")?;
            }
            "OPTS" => self.say("501 Option not understood.")?,
            "TYPE" => self.say("200 Switching mode")?,
            "NOOP" => self.say("200 NOOP ok")?,
            "PWD" => self.say("257 \"/\" is the current directory")?,
            "CWD" if path.is_dir() => {
                self.cwd = name;
                self.say("250 Directory changed")?;
            }
            "CWD" => self.say("550 Failed to change directory.")?,
            "EPSV" if self.options.no_epsv => self.say("500 Unknown command.")?,
            "EPSV" => {
                let port = self.listen();
                let port = if self.options.hostile == Some(Hostile::BadPasv) {
                    0
                } else {
                    port
                };
                self.say(&format!("229 Entering Extended Passive Mode (|||{port}|)"))?;
            }
            "PASV" => {
                let port = self.listen();
                let host = match self.options.hostile {
                    Some(Hostile::BadPasv) => "1,2,3,4,0,0".to_owned(),
                    Some(Hostile::PasvElsewhere) => {
                        format!("192,0,2,1,{},{}", port / 256, port % 256)
                    }
                    _ => format!("127,0,0,1,{},{}", port / 256, port % 256),
                };
                self.say(&format!("227 Entering Passive Mode ({host})"))?;
            }
            _ => self.files(verb, &name, path)?,
        }
        Ok(true)
    }

    /// Answers the commands about listings and files.
    fn files(&mut self, verb: &str, name: &str, path: PathBuf) -> std::io::Result<()> {
        match verb {
            "MLSD" if self.options.format != ListFormat::Mlsd => {
                self.say("500 Unknown command.")?;
            }
            "LIST" | "MLSD" if !name.is_empty() && self.options.list_self && path.is_dir() => {
                let own = name.rsplit('/').next().unwrap_or_default().to_owned();
                let body = self.line(&own, 'd', 0);
                self.send_data(&body)?;
            }
            "LIST" | "MLSD" => {
                let name = if name.is_empty() {
                    self.cwd.as_str()
                } else {
                    name
                };
                let (dir, is_root) = (self.local(name), name.trim_matches('/').is_empty());
                if dir.is_dir() {
                    let body = self.listing(&dir, is_root);
                    self.send_data(&body)?;
                } else {
                    self.say("550 Failed to open directory.")?;
                }
            }
            "MFMT" if self.options.mfmt => self.mfmt(name)?,
            "RETR" => match std::fs::read(&path) {
                Ok(bytes) if path.is_file() => self.send_data(&bytes)?,
                _ => {
                    self.passive = None;
                    self.say("550 Failed to open file.")?;
                }
            },
            "STOR" => self.store(&path)?,
            "DELE" if path.is_file() => {
                std::fs::remove_file(&path)?;
                self.say("250 Delete operation successful.")?;
            }
            "DELE" => self.say("550 Delete operation failed.")?,
            "MKD" if std::fs::create_dir(&path).is_ok() => {
                self.say(&format!("257 \"{name}\" created"))?;
            }
            "MKD" => self.say("550 Create directory operation failed.")?,
            "RMD" if std::fs::remove_dir(&path).is_ok() => {
                self.say("250 Remove directory operation successful.")?;
            }
            "RMD" => self.say("550 Remove directory operation failed.")?,
            "RNFR" if path.exists() => {
                self.rename_from = Some(path);
                self.say("350 Ready for RNTO.")?;
            }
            "RNFR" => self.say("550 RNFR command failed.")?,
            "RNTO" if self.options.no_overwrite && path.exists() => {
                self.rename_from = None;
                self.say("553 Rename failed: the name is taken.")?;
            }
            // As most servers do, replaces what is there.
            "RNTO" => match self.rename_from.take() {
                Some(ref from) if std::fs::rename(from, &path).is_ok() => {
                    self.say("250 Rename successful.")?;
                }
                _ => self.say("550 Rename failed.")?,
            },
            "SIZE" if self.options.no_size => self.say("502 Command not implemented.")?,
            "SIZE" if self.options.size_bare_only && name.contains('/') => {
                self.say("550 No directory traversal allowed in SIZE param")?;
            }
            "SIZE" if path.is_file() => {
                let size = std::fs::metadata(&path)?.len();
                self.say(&format!("213 {size}"))?;
            }
            "SIZE" => self.say("550 Could not get file size.")?,
            "MDTM" if path.exists() => {
                let time = self.options.mdtm.unwrap_or("20240115154500");
                self.say(&format!("213 {time}"))?;
            }
            "MDTM" => self.say("550 Could not get file modification time.")?,
            "MLST" if self.options.format == ListFormat::Mlsd => self.mlst(name, &path)?,
            "MLST" => self.say("550 No such file or directory.")?,
            _ => self.say("502 Command not implemented.")?,
        }
        Ok(())
    }

    /// Answers `MFMT <YYYYMMDDHHMMSS> <path>`.
    fn mfmt(&mut self, arg: &str) -> std::io::Result<()> {
        let dated = arg.split_once(' ').and_then(|(stamp, name)| {
            let civil = jiff::civil::DateTime::strptime("%Y%m%d%H%M%S", stamp).ok()?;
            let at = civil.to_zoned(jiff::tz::TimeZone::UTC).ok()?.timestamp();
            arke_core::fs::set_modified(&self.local(name), at.into()).ok()
        });
        match dated {
            Some(()) => self.say(&format!("213 Modify={arg}")),
            None => self.say("550 Could not set the time."),
        }
    }

    /// Answers MLST.
    fn mlst(&mut self, name: &str, path: &Path) -> std::io::Result<()> {
        if path.exists() {
            let facts = if path.is_dir() {
                "type=dir;modify=20240115154500;".to_owned()
            } else {
                let size = std::fs::metadata(path)?.len();
                format!("type=file;size={size};modify=20240115154500;")
            };
            return self.say(&format!("250-Listing {name}\r\n {facts} {name}\r\n250 End"));
        }
        match self.options.mlst_missing {
            None => self.say("550 No such file or directory."),
            Some(MlstMissing::Syntax) => self.say("501 No such file or directory."),
            Some(MlstMissing::Empty) => self.say("250 End"),
            Some(MlstMissing::ParentListing) => {
                let parent = path
                    .parent()
                    .filter(|parent| parent.is_dir())
                    .unwrap_or(self.root);
                let body = self.listing(parent, false);
                let mut text = format!("250-Listing {name}\r\n").into_bytes();
                for line in body.split_inclusive(|b| *b == b'\n') {
                    text.push(b' ');
                    text.extend_from_slice(line);
                }
                text.extend_from_slice(b"250 End\r\n");
                self.out.write_all(&text)
            }
        }
    }
}
