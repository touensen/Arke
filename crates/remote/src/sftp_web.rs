// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! SFTP in a browser: there is none. A page can't open a connection of its own, so signing in
//! fails and nothing after it is ever reached.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use arke_core::Entry;
use arke_core::remote::RemoteUrl;

use crate::error::{RemoteError, RemoteResult};
use crate::known_hosts::KnownHosts;

#[derive(Clone, Default)]
pub(crate) struct SshAuth {
    pub(crate) secret: Option<String>,
    #[expect(dead_code, reason = "no connection is made with it")]
    pub(crate) key_file: Option<PathBuf>,
    #[expect(dead_code, reason = "no connection is made with it")]
    pub(crate) allow_sha1: bool,
}

pub(crate) enum SftpConn {}

pub(crate) enum File {}

pub(crate) async fn connect(
    _url: &RemoteUrl,
    _auth: &SshAuth,
    _known: Arc<KnownHosts>,
) -> RemoteResult<SftpConn> {
    Err(RemoteError::Unsupported)
}

impl SftpConn {
    pub(crate) fn is_closed(&self) -> bool {
        match *self {}
    }
    pub(crate) async fn list(&self, _path: &str) -> RemoteResult<Vec<Entry>> {
        match *self {}
    }
    pub(crate) async fn stat(&self, _path: &str) -> RemoteResult<Entry> {
        match *self {}
    }
    pub(crate) async fn open(&self, _path: &str) -> RemoteResult<File> {
        match *self {}
    }
    pub(crate) async fn create(&self, _path: &str) -> RemoteResult<File> {
        match *self {}
    }
    pub(crate) async fn read_head(&self, _path: &str, _len: u64) -> RemoteResult<Vec<u8>> {
        match *self {}
    }
    pub(crate) async fn set_modified(&self, _path: &str, _time: SystemTime) -> RemoteResult<()> {
        match *self {}
    }
    pub(crate) async fn mkdir(&self, _path: &str) -> RemoteResult<()> {
        match *self {}
    }
    pub(crate) async fn rename(&self, _from: &str, _to: &str) -> RemoteResult<()> {
        match *self {}
    }
    pub(crate) async fn remove_file(&self, _path: &str) -> RemoteResult<()> {
        match *self {}
    }
    pub(crate) async fn remove_dir(&self, _path: &str) -> RemoteResult<()> {
        match *self {}
    }
}

pub(crate) async fn write_chunk(file: &mut File, _bytes: &[u8]) -> RemoteResult<()> {
    match *file {}
}

pub(crate) async fn finish(file: File) -> RemoteResult<()> {
    match file {}
}

pub(crate) async fn read_chunk(file: &mut File, _buf: &mut [u8]) -> RemoteResult<usize> {
    match *file {}
}
