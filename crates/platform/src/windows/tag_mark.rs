// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The copy of an item's tags kept with the item itself, and the number the file system knows it
//! by: what tells its tags again once it was moved by another program, or Arke's own list of
//! them is lost.
//!
//! - The tags are in a stream of their own beside the file's data, `arke.tags`, on file systems
//!   that have such streams (NTFS, ReFS, most file servers). The data isn't touched and the date
//!   it was modified stays.
//! - Not in a folder a sync client looks after: the client would send every tagged file again.
//!   Nor in a file that is still in the cloud, which writing would fetch.
//! - The number stays when an item is renamed or moved on its drive, so one that is gone from its
//!   place is found by it ([`locate`]).
//!
//! Everything here opens files: background threads only.

use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};

use arke_core::tags::{FileId, Mark, mark_text, merged, read_mark_text};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    ExtendedFileIdType, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_ID_INFO,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FileBasicInfo, FileIdInfo, GETFINALPATHNAMEBYHANDLE_FLAGS,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
    OpenFileById, SetFileInformationByHandle, VOLUME_NAME_DOS,
};
use windows::Win32::System::SystemServices::{FILE_NAMED_STREAMS, FILE_SUPPORTS_OPEN_BY_FILE_ID};
use windows::core::Owned;

use crate::tag_mark::Whereabouts;
use crate::windows::cloud::in_sync_root;

/// The stream the tags are in.
const STREAM: &str = ":arke.tags";
/// Longest text read from it: more than any number of tags takes, less than what another program
/// could put under the same name.
const LONGEST: u64 = 64 * 1024;
/// As a time of [`FILE_BASIC_INFO`]: what is done through this handle leaves the file's as it is.
const LEAVE: i64 = -1;

fn stream_of(path: &Path) -> PathBuf {
    let mut stream = arke_core::path::verbatim(path).into_os_string();
    stream.push(STREAM);
    stream.into()
}

/// Opens the item itself, links not followed, for its attributes only: no program that has it
/// open minds, and nothing in the cloud is fetched.
fn open_item(path: &Path, access: u32, share: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(arke_core::path::verbatim(path))
}

const SHARE_ALL: u32 = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0;

fn basic_info(file: &File) -> io::Result<FILE_BASIC_INFO> {
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: `file` is open, and `info` is a buffer of the size given.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileBasicInfo,
            (&raw mut info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    }?;
    Ok(info)
}

fn set_basic_info(file: &File, info: &FILE_BASIC_INFO) -> io::Result<()> {
    // SAFETY: `file` is open with FILE_WRITE_ATTRIBUTES, and `info` is of the size given.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileBasicInfo,
            std::ptr::from_ref(info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    }?;
    Ok(())
}

/// Whether the item's data is only in the cloud: opening its streams could fetch it.
fn in_the_cloud(file: &File) -> io::Result<bool> {
    let recalls = (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_OFFLINE)
        .0;
    Ok(file.metadata()?.file_attributes() & recalls != 0)
}

fn read_stream(path: &Path) -> io::Result<Vec<Mark>> {
    let opened = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(stream_of(path));
    let file = match opened {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut text = Vec::new();
    file.take(LONGEST).read_to_end(&mut text)?;
    Ok(read_mark_text(&text))
}

/// The tags kept with the item at `path`; none where it has none or can't have any.
pub fn read(path: &Path) -> Vec<Mark> {
    let read = open_item(path, FILE_READ_ATTRIBUTES.0, SHARE_ALL)
        .and_then(|item| in_the_cloud(&item))
        .and_then(|away| {
            if away {
                Ok(Vec::new())
            } else {
                read_stream(path)
            }
        });
    read.unwrap_or_default()
}

/// Keeps the `now` tags with the item at `path`, beside those there that aren't `ours`. The date
/// it was modified stays. An error where nothing can be kept with it, which is no failure of the
/// tagging: Arke's list has them.
pub fn write(path: &Path, now: &[Mark], ours: &dyn Fn(&str) -> bool) -> io::Result<()> {
    if path.parent().is_none_or(in_sync_root) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    // Held open, and not for deleting, so the item can't be moved away meanwhile: opening the
    // stream would then make an empty file at its old place.
    let item = open_item(
        path,
        FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0,
        FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0,
    )?;
    if in_the_cloud(&item)? {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let before = basic_info(&item)?;
    let says = read_stream(path)?;
    let says_now = merged(&says, now, ours);
    if says_now == says {
        return Ok(());
    }
    if says_now.is_empty() {
        // Of a path with a stream's name, only the stream.
        std::fs::remove_file(stream_of(path))?;
    } else {
        let mut stream = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(stream_of(path))?;
        let _ = set_basic_info(
            &stream,
            &FILE_BASIC_INFO {
                LastWriteTime: LEAVE,
                LastAccessTime: LEAVE,
                ..FILE_BASIC_INFO::default()
            },
        );
        stream.write_all(mark_text(&says_now).as_bytes())?;
    }
    // Where that wasn't heeded (a file server, a stream deleted), it is put back.
    if basic_info(&item)?.LastWriteTime != before.LastWriteTime {
        set_basic_info(
            &item,
            &FILE_BASIC_INFO {
                LastWriteTime: before.LastWriteTime,
                ..FILE_BASIC_INFO::default()
            },
        )?;
    }
    Ok(())
}

fn id_of(file: &File) -> io::Result<FileId> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: `file` is open, and `info` is a buffer of the size given.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }?;
    Ok(FileId {
        volume: info.VolumeSerialNumber,
        item: u128::from_le_bytes(info.FileId.Identifier),
    })
}

/// Whether the drive `file` is on keeps a number for an item as long as the item lives, and finds
/// it by that. FAT's numbers are places on the disk, which another file takes over.
fn numbers_last(file: &File) -> bool {
    let mut flags = 0;
    // SAFETY: `file` is open, and `flags` outlives the call.
    let asked = unsafe {
        GetVolumeInformationByHandleW(
            HANDLE(file.as_raw_handle()),
            None,
            None,
            None,
            Some(&raw mut flags),
            None,
        )
    };
    let needed = FILE_NAMED_STREAMS | FILE_SUPPORTS_OPEN_BY_FILE_ID;
    asked.is_ok() && flags & needed == needed
}

/// The number the file system knows the item at `path` by; `None` where there is none that lasts.
pub fn file_id(path: &Path) -> Option<FileId> {
    let item = open_item(path, FILE_READ_ATTRIBUTES.0, SHARE_ALL).ok()?;
    numbers_last(&item).then(|| id_of(&item).ok()).flatten()
}

/// Where the item numbered `id` is, which was at `last`.
pub fn locate(id: FileId, last: &Path) -> Whereabouts {
    let Some(root) = last
        .ancestors()
        .last()
        .filter(|root| root.parent().is_none())
    else {
        return Whereabouts::Unknown;
    };
    // Without its drive, or with another in its place, nothing is known.
    let Ok(drive) = open_item(root, FILE_READ_ATTRIBUTES.0, SHARE_ALL) else {
        return Whereabouts::Unknown;
    };
    if !numbers_last(&drive) || id_of(&drive).is_ok_and(|root| root.volume != id.volume) {
        return Whereabouts::Unknown;
    }
    let wanted = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: ExtendedFileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 {
            ExtendedFileId: windows::Win32::Storage::FileSystem::FILE_ID_128 {
                Identifier: id.item.to_le_bytes(),
            },
        },
    };
    // SAFETY: `drive` is open on the volume asked, and `wanted` outlives the call.
    let found = unsafe {
        OpenFileById(
            HANDLE(drive.as_raw_handle()),
            &raw const wanted,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    let Ok(found) = found else {
        return Whereabouts::Gone;
    };
    // SAFETY: OpenFileById opened the handle for this function alone; it is closed once, on drop.
    let found = unsafe { Owned::new(found) };
    path_of(*found).map_or(Whereabouts::Unknown, Whereabouts::at)
}

/// The path of what is open as `item`.
fn path_of(item: HANDLE) -> Option<PathBuf> {
    let flags = GETFINALPATHNAMEBYHANDLE_FLAGS(VOLUME_NAME_DOS.0);
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: `item` is open, and `buf` is writable for its length.
        let len = unsafe { GetFinalPathNameByHandleW(item, &mut buf, flags) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            let path = PathBuf::from(String::from_utf16(&buf[..len]).ok()?);
            return Some(arke_core::path::unverbatim(&path));
        }
        buf.resize(len + 1, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::tags::TagColor;

    fn mark(name: &str) -> Mark {
        Mark {
            name: name.to_owned(),
            color: Some(TagColor::Blue),
        }
    }

    fn modified(path: &Path) -> std::time::SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    /// Long enough for a write to have another time.
    fn a_moment() {
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    #[test]
    fn tags_are_kept_beside_the_data_and_the_date_stays() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("報告.txt");
        std::fs::write(&file, "what it says").unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        for path in [&file, &folder] {
            let date = modified(path);
            assert_eq!(read(path), []);
            a_moment();
            write(path, &[mark("工作"), mark("urgent")], &|_| true).unwrap();
            assert_eq!(read(path), [mark("工作"), mark("urgent")]);
            assert_eq!(modified(path), date, "after tagging {}", path.display());
            write(path, &[], &|_| true).unwrap();
            assert_eq!(read(path), []);
            assert_eq!(modified(path), date, "after untagging {}", path.display());
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "what it says");
        assert!(folder.is_dir());
    }

    /// Someone else's tags on a shared file stay when this user's change.
    #[test]
    fn tags_of_others_stay() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "a").unwrap();
        write(&file, &[mark("theirs"), mark("mine")], &|_| true).unwrap();
        write(&file, &[mark("new")], &|name| name != "theirs").unwrap();
        assert_eq!(read(&file), [mark("new"), mark("theirs")]);
    }

    /// A file that is gone isn't made again by keeping tags with it.
    #[test]
    fn nothing_is_made_where_the_item_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gone.txt");
        write(&file, &[mark("a")], &|_| true).unwrap_err();
        assert!(!file.exists());
    }

    #[test]
    fn an_item_moved_on_its_drive_is_found_by_its_number() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.txt");
        let new = dir.path().join("sub").join("new.txt");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(&old, "a").unwrap();
        let id = file_id(&old).unwrap();
        assert_eq!(file_id(&old), Some(id));
        std::fs::rename(&old, &new).unwrap();
        assert_eq!(file_id(&new), Some(id));
        let Whereabouts::At(found) = locate(id, &old) else {
            panic!("not found");
        };
        assert_eq!(found.file_name().unwrap(), "new.txt");
        assert_eq!(file_id(&found), Some(id));
        std::fs::remove_file(&new).unwrap();
        assert_eq!(locate(id, &old), Whereabouts::Gone);
        assert_eq!(
            locate(id, Path::new(r"\\no-such-server\share\old.txt")),
            Whereabouts::Unknown
        );
    }
}
