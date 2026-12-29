//! Files kept in memory, for Arke in a browser. They are gone when the page is.

use crate::collections::BTreeMap;
use crate::ffi::{OsStr, OsString};
use crate::fmt;
use crate::fs::TryLockError;
use crate::io::{self, BorrowedCursor, ErrorKind, IoSlice, IoSliceMut, SeekFrom};
use crate::path::{Component, Path, PathBuf};
use crate::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
pub use crate::sys::fs::common::{Dir, ExtraHomeDirs, ExtraMediaDirs};
use crate::sys::time::SystemTime;
use crate::sys::unsupported;
use crate::vec;

type Children = BTreeMap<OsString, Arc<Node>>;

static CHANGES: crate::sync::atomic::AtomicU32 = crate::sync::atomic::AtomicU32::new(0);

/// Goes up whenever a file or a folder changes.
#[unsafe(no_mangle)]
pub fn __arke_fs_changes() -> u32 {
    CHANGES.load(crate::sync::atomic::Ordering::Relaxed)
}

/// A number that stays with a file when it is renamed or moved.
#[unsafe(no_mangle)]
pub fn __arke_fs_id(path: &Path) -> u32 {
    find(path).map_or(0, |node| Arc::as_ptr(&node) as usize as u32)
}

/// The names in a folder with the numbers of the files.
#[unsafe(no_mangle)]
pub fn __arke_fs_ids(path: &Path) -> crate::vec::Vec<(OsString, u32, bool)> {
    let Ok(node) = find(path) else {
        return crate::vec::Vec::new();
    };
    let Ok(children) = node.children() else {
        return crate::vec::Vec::new();
    };
    children
        .iter()
        .map(|(name, node)| {
            let folder = matches!(node.body, Body::Dir(_));
            (name.clone(), Arc::as_ptr(node) as usize as u32, folder)
        })
        .collect()
}

struct Node {
    body: Body,
    meta: Mutex<Meta>,
}

enum Body {
    Dir(Mutex<Children>),
    File(Mutex<Contents>),
}

/// A file can be longer than what was written to it: the rest reads as zeros and takes no room.
#[derive(Default)]
struct Contents {
    written: Vec<u8>,
    len: u64,
}

#[derive(Clone, Copy)]
struct Meta {
    created: SystemTime,
    modified: SystemTime,
    accessed: SystemTime,
    readonly: bool,
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

fn missing() -> io::Error {
    io::const_error!(ErrorKind::NotFound, "no such file or folder")
}

fn exists_already() -> io::Error {
    io::const_error!(ErrorKind::AlreadyExists, "the name is taken")
}

fn no_folder() -> io::Error {
    io::const_error!(ErrorKind::NotADirectory, "not a folder")
}

fn is_folder() -> io::Error {
    io::const_error!(ErrorKind::IsADirectory, "is a folder")
}

fn denied() -> io::Error {
    io::const_error!(ErrorKind::PermissionDenied, "not allowed")
}

impl Node {
    fn new(body: Body) -> Arc<Node> {
        let now = SystemTime::now();
        let meta = Meta { created: now, modified: now, accessed: now, readonly: false };
        Arc::new(Node { body, meta: Mutex::new(meta) })
    }

    fn dir() -> Arc<Node> {
        Self::new(Body::Dir(Mutex::default()))
    }

    fn file() -> Arc<Node> {
        Self::new(Body::File(Mutex::default()))
    }

    fn children(&self) -> io::Result<MutexGuard<'_, Children>> {
        match &self.body {
            Body::Dir(children) => Ok(lock(children)),
            Body::File(_) => Err(no_folder()),
        }
    }

    fn contents(&self) -> io::Result<MutexGuard<'_, Contents>> {
        match &self.body {
            Body::File(contents) => Ok(lock(contents)),
            Body::Dir(_) => Err(is_folder()),
        }
    }

    fn touch(&self) {
        CHANGES.fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
        lock(&self.meta).modified = SystemTime::now();
    }

    fn attr(&self) -> FileAttr {
        let (dir, size) = match &self.body {
            Body::Dir(_) => (true, 0),
            Body::File(contents) => (false, lock(contents).len),
        };
        FileAttr { dir, size, meta: *lock(&self.meta) }
    }
}

fn root() -> Arc<Node> {
    static ROOT: OnceLock<Arc<Node>> = OnceLock::new();
    ROOT.get_or_init(Node::dir).clone()
}

/// The names on the way to `path`, without `.` and `..`.
fn names(path: &Path) -> Vec<&OsStr> {
    let mut names = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => names.push(name),
            Component::ParentDir => {
                names.pop();
            }
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
        }
    }
    names
}

fn walk(names: &[&OsStr]) -> io::Result<Arc<Node>> {
    let mut at = root();
    for name in names {
        let next = at.children()?.get(*name).cloned().ok_or_else(missing)?;
        at = next;
    }
    Ok(at)
}

fn find(path: &Path) -> io::Result<Arc<Node>> {
    if path.as_os_str().is_empty() {
        return Err(missing());
    }
    walk(&names(path))
}

/// The folder `path` is in, and its name there.
fn place(path: &Path) -> io::Result<(Arc<Node>, OsString)> {
    let names = names(path);
    let (name, before) = names.split_last().ok_or_else(denied)?;
    Ok((walk(before)?, (*name).to_owned()))
}

pub struct File {
    node: Arc<Node>,
    at: Arc<Mutex<u64>>,
    read: bool,
    write: bool,
    append: bool,
}

#[derive(Clone)]
pub struct FileAttr {
    dir: bool,
    size: u64,
    meta: Meta,
}

pub struct ReadDir {
    root: Arc<PathBuf>,
    left: vec::IntoIter<(OsString, Arc<Node>)>,
}

pub struct DirEntry {
    root: Arc<PathBuf>,
    name: OsString,
    node: Arc<Node>,
}

#[derive(Clone, Debug)]
pub struct OpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    pub(super) nofollow: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct FileTimes {
    accessed: Option<SystemTime>,
    modified: Option<SystemTime>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FilePermissions {
    readonly: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FileType {
    dir: bool,
}

#[derive(Debug)]
pub struct DirBuilder {}

impl FileAttr {
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn perm(&self) -> FilePermissions {
        FilePermissions { readonly: self.meta.readonly }
    }

    pub fn file_type(&self) -> FileType {
        FileType { dir: self.dir }
    }

    pub fn modified(&self) -> io::Result<SystemTime> {
        Ok(self.meta.modified)
    }

    pub fn accessed(&self) -> io::Result<SystemTime> {
        Ok(self.meta.accessed)
    }

    pub fn created(&self) -> io::Result<SystemTime> {
        Ok(self.meta.created)
    }
}

impl FilePermissions {
    pub fn readonly(&self) -> bool {
        self.readonly
    }

    pub fn set_readonly(&mut self, readonly: bool) {
        self.readonly = readonly;
    }
}

impl FileTimes {
    pub fn set_accessed(&mut self, t: SystemTime) {
        self.accessed = Some(t);
    }

    pub fn set_modified(&mut self, t: SystemTime) {
        self.modified = Some(t);
    }
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        self.dir
    }

    pub fn is_file(&self) -> bool {
        !self.dir
    }

    pub fn is_symlink(&self) -> bool {
        false
    }
}

impl ReadDir {
    pub fn dir(&self) -> io::Result<Dir> {
        Dir::open_for_traversal(&self.root)
    }
}

impl fmt::Debug for ReadDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.root, f)
    }
}

impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<io::Result<DirEntry>> {
        let (name, node) = self.left.next()?;
        Some(Ok(DirEntry { root: self.root.clone(), name, node }))
    }
}

impl DirEntry {
    pub fn path(&self) -> PathBuf {
        self.root.join(&self.name)
    }

    pub fn file_name(&self) -> OsString {
        self.name.clone()
    }

    pub fn metadata(&self) -> io::Result<FileAttr> {
        Ok(self.node.attr())
    }

    pub fn file_type(&self) -> io::Result<FileType> {
        Ok(FileType { dir: matches!(self.node.body, Body::Dir(_)) })
    }
}

impl OpenOptions {
    pub fn new() -> OpenOptions {
        OpenOptions {
            read: false,
            write: false,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
            nofollow: false,
        }
    }

    pub fn read(&mut self, read: bool) {
        self.read = read;
    }
    pub fn write(&mut self, write: bool) {
        self.write = write;
    }
    pub fn append(&mut self, append: bool) {
        self.append = append;
    }
    pub fn truncate(&mut self, truncate: bool) {
        self.truncate = truncate;
    }
    pub fn create(&mut self, create: bool) {
        self.create = create;
    }
    pub fn create_new(&mut self, create_new: bool) {
        self.create_new = create_new;
    }
    pub fn nofollow(&mut self, nofollow: bool) {
        self.nofollow = nofollow;
    }
}

impl File {
    pub fn open(path: &Path, opts: &OpenOptions) -> io::Result<File> {
        let write = opts.write || opts.append;
        let node = if opts.create || opts.create_new {
            let (folder, name) = place(path)?;
            let mut children = folder.children()?;
            match children.get(&name) {
                Some(_) if opts.create_new => return Err(exists_already()),
                Some(node) => node.clone(),
                None => {
                    let node = Node::file();
                    children.insert(name, node.clone());
                    drop(children);
                    folder.touch();
                    node
                }
            }
        } else {
            find(path)?
        };
        if write {
            let mut contents = node.contents()?;
            if lock(&node.meta).readonly {
                return Err(denied());
            }
            if opts.truncate {
                *contents = Contents::default();
                drop(contents);
                node.touch();
            }
        }
        Ok(File { node, at: Arc::default(), read: opts.read, write, append: opts.append })
    }

    pub fn file_attr(&self) -> io::Result<FileAttr> {
        Ok(self.node.attr())
    }

    pub fn fsync(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn datasync(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn lock(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn lock_shared(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn try_lock(&self) -> Result<(), TryLockError> {
        Ok(())
    }

    pub fn try_lock_shared(&self) -> Result<(), TryLockError> {
        Ok(())
    }

    pub fn unlock(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn truncate(&self, size: u64) -> io::Result<()> {
        if !self.write {
            return Err(denied());
        }
        let mut contents = self.node.contents()?;
        if (contents.written.len() as u64) > size {
            contents.written.truncate(size as usize);
        }
        contents.len = size;
        drop(contents);
        self.node.touch();
        Ok(())
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.read {
            return Err(denied());
        }
        let mut at = lock(&self.at);
        let contents = self.node.contents()?;
        let n = contents.len.saturating_sub(*at).min(buf.len() as u64) as usize;
        let from = (*at).min(contents.written.len() as u64) as usize;
        let written = (contents.written.len() - from).min(n);
        buf[..written].copy_from_slice(&contents.written[from..from + written]);
        buf[written..n].fill(0);
        *at += n as u64;
        Ok(n)
    }

    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        io::default_read_vectored(|buf| self.read(buf), bufs)
    }

    pub fn is_read_vectored(&self) -> bool {
        false
    }

    pub fn read_buf(&self, cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        io::default_read_buf(|buf| self.read(buf), cursor)
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        if !self.write {
            return Err(denied());
        }
        let mut at = lock(&self.at);
        let mut contents = self.node.contents()?;
        if self.append {
            *at = contents.len;
        }
        let from = *at as usize;
        if contents.written.len() < from + buf.len() {
            contents.written.resize(from + buf.len(), 0);
        }
        contents.written[from..from + buf.len()].copy_from_slice(buf);
        contents.len = contents.len.max(contents.written.len() as u64);
        *at += buf.len() as u64;
        drop(contents);
        self.node.touch();
        Ok(buf.len())
    }

    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        io::default_write_vectored(|buf| self.write(buf), bufs)
    }

    pub fn is_write_vectored(&self) -> bool {
        false
    }

    pub fn flush(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn seek(&self, pos: SeekFrom) -> io::Result<u64> {
        let mut at = lock(&self.at);
        let (from, by) = match pos {
            SeekFrom::Start(to) => (to, 0),
            SeekFrom::Current(by) => (*at, by),
            SeekFrom::End(by) => (self.node.attr().size, by),
        };
        *at = from.checked_add_signed(by).ok_or(io::const_error!(
            ErrorKind::InvalidInput,
            "seek to before the start",
        ))?;
        Ok(*at)
    }

    pub fn size(&self) -> Option<io::Result<u64>> {
        Some(Ok(self.node.attr().size))
    }

    pub fn tell(&self) -> io::Result<u64> {
        Ok(*lock(&self.at))
    }

    pub fn duplicate(&self) -> io::Result<File> {
        Ok(File {
            node: self.node.clone(),
            at: self.at.clone(),
            read: self.read,
            write: self.write,
            append: self.append,
        })
    }

    pub fn set_permissions(&self, perm: FilePermissions) -> io::Result<()> {
        lock(&self.node.meta).readonly = perm.readonly;
        Ok(())
    }

    pub fn set_times(&self, times: FileTimes) -> io::Result<()> {
        set_node_times(&self.node, times);
        Ok(())
    }
}

fn set_node_times(node: &Node, times: FileTimes) {
    let mut meta = lock(&node.meta);
    if let Some(accessed) = times.accessed {
        meta.accessed = accessed;
    }
    if let Some(modified) = times.modified {
        meta.modified = modified;
    }
}

impl DirBuilder {
    pub fn new() -> DirBuilder {
        DirBuilder {}
    }

    pub fn mkdir(&self, path: &Path) -> io::Result<()> {
        let names = names(path);
        let Some((name, before)) = names.split_last() else {
            return Err(exists_already());
        };
        let folder = walk(before)?;
        let mut children = folder.children()?;
        if children.contains_key(*name) {
            return Err(exists_already());
        }
        children.insert((*name).to_owned(), Node::dir());
        drop(children);
        folder.touch();
        Ok(())
    }
}

impl fmt::Debug for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("File").finish_non_exhaustive()
    }
}

pub fn readdir(path: &Path) -> io::Result<ReadDir> {
    let node = find(path)?;
    let all: Vec<_> =
        node.children()?.iter().map(|(name, node)| (name.clone(), node.clone())).collect();
    Ok(ReadDir { root: Arc::new(path.to_owned()), left: all.into_iter() })
}

pub fn unlink(path: &Path) -> io::Result<()> {
    let (folder, name) = place(path)?;
    let mut children = folder.children()?;
    match children.get(&name).map(|node| &node.body) {
        None => return Err(missing()),
        Some(Body::Dir(_)) => return Err(is_folder()),
        Some(Body::File(_)) => {}
    }
    children.remove(&name);
    drop(children);
    folder.touch();
    Ok(())
}

pub fn rename(old: &Path, new: &Path) -> io::Result<()> {
    let (from, old_name) = place(old)?;
    let (to, new_name) = place(new)?;
    let (old_names, new_names) = (names(old), names(new));
    if new_names.len() > old_names.len() && new_names.starts_with(&old_names) {
        return Err(io::const_error!(ErrorKind::InvalidInput, "a folder can't go into itself"));
    }
    let node = from.children()?.get(&old_name).cloned().ok_or_else(missing)?;
    let there = to.children()?.get(&new_name).cloned();
    if let Some(there) = there
        && !Arc::ptr_eq(&there, &node)
    {
        match (&node.body, &there.body) {
            (Body::File(_), Body::File(_)) => {}
            (Body::Dir(_), Body::Dir(children)) if lock(children).is_empty() => {}
            _ => return Err(exists_already()),
        }
    }
    from.children()?.remove(&old_name);
    to.children()?.insert(new_name, node);
    from.touch();
    to.touch();
    Ok(())
}

pub fn rename_noreplace(old: &Path, new: &Path) -> io::Result<()> {
    if find(new).is_ok() {
        return Err(exists_already());
    }
    rename(old, new)
}

pub fn set_perm(path: &Path, perm: FilePermissions) -> io::Result<()> {
    lock(&find(path)?.meta).readonly = perm.readonly;
    Ok(())
}

pub fn set_perm_nofollow(path: &Path, perm: FilePermissions) -> io::Result<()> {
    set_perm(path, perm)
}

pub fn set_times(path: &Path, times: FileTimes) -> io::Result<()> {
    set_node_times(&*find(path)?, times);
    Ok(())
}

pub fn set_times_nofollow(path: &Path, times: FileTimes) -> io::Result<()> {
    set_times(path, times)
}

pub fn rmdir(path: &Path) -> io::Result<()> {
    let (folder, name) = place(path)?;
    let mut children = folder.children()?;
    match children.get(&name).map(|node| &node.body) {
        None => return Err(missing()),
        Some(Body::File(_)) => return Err(no_folder()),
        Some(Body::Dir(inside)) if !lock(inside).is_empty() => {
            return Err(io::const_error!(ErrorKind::DirectoryNotEmpty, "the folder is not empty"));
        }
        Some(Body::Dir(_)) => {}
    }
    children.remove(&name);
    drop(children);
    folder.touch();
    Ok(())
}

pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    let (folder, name) = place(path)?;
    let mut children = folder.children()?;
    match children.get(&name).map(|node| &node.body) {
        None => return Err(missing()),
        Some(Body::File(_)) => return Err(no_folder()),
        Some(Body::Dir(_)) => {}
    }
    let gone = children.remove(&name);
    drop(children);
    drop(gone);
    folder.touch();
    Ok(())
}

pub fn exists(path: &Path) -> io::Result<bool> {
    Ok(find(path).is_ok())
}

pub fn readlink(_: &Path) -> io::Result<PathBuf> {
    Err(io::const_error!(ErrorKind::InvalidInput, "not a link"))
}

pub fn symlink(_original: &Path, _link: &Path) -> io::Result<()> {
    unsupported()
}

pub fn link(_src: &Path, _dst: &Path) -> io::Result<()> {
    unsupported()
}

pub fn stat(path: &Path) -> io::Result<FileAttr> {
    Ok(find(path)?.attr())
}

pub fn lstat(path: &Path) -> io::Result<FileAttr> {
    stat(path)
}

pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    let names = names(path);
    walk(&names)?;
    let mut whole = PathBuf::from("/");
    whole.extend(names);
    Ok(whole)
}

pub fn copy(from: &Path, to: &Path) -> io::Result<u64> {
    let source = find(from)?;
    let (written, len) = {
        let contents = source.contents()?;
        (contents.written.clone(), contents.len)
    };
    let mut opts = OpenOptions::new();
    opts.write(true);
    opts.create(true);
    opts.truncate(true);
    let target = File::open(to, &opts)?;
    *target.node.contents()? = Contents { written, len };
    lock(&target.node.meta).readonly = lock(&source.meta).readonly;
    Ok(len)
}
