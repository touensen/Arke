// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Gives a drive back when Windows wants it for itself.
//!
//! Following a journal takes an open handle to the volume, and Windows doesn't eject, lock or
//! dismount a volume with open handles. It asks whoever registered for that volume first, and
//! goes ahead once they have answered: [`Lent`] closes what is held before it answers (#2557).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_MapCrToWin32Err, CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICECUSTOMEVENT,
    CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE,
    CM_NOTIFY_ACTION_DEVICEREMOVEPENDING, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER,
    CM_NOTIFY_FILTER_0, CM_NOTIFY_FILTER_0_1, CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE,
    CM_Register_Notification, CR_SUCCESS, HCMNOTIFICATION,
};
use windows::Win32::Foundation::{ERROR_GEN_FAILURE, ERROR_SUCCESS, HANDLE, WIN32_ERROR};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{GUID_IO_VOLUME_DISMOUNT, GUID_IO_VOLUME_LOCK};
use windows::core::{GUID, Owned, PCWSTR};

use crate::sec::OwnedHandle;

/// Something that keeps a volume open, for as long as nobody else wants the volume. Dropped by
/// itself when Windows asks for it; [`Self::with`] then has nothing to give any more.
pub(crate) struct Lent<T> {
    /// First, so it is dropped first: unregistering waits for a notice being answered, which
    /// reads `shared`.
    notify: windows::core::Result<Owned<HCMNOTIFICATION>>,
    shared: Arc<Shared<T>>,
}

struct Shared<T> {
    /// Locked while it is in use, so a notice is answered only once it is closed.
    held: Mutex<Option<T>>,
    /// Set before `held` is waited for, so that whoever uses it over and over stops doing so.
    wanted: AtomicBool,
    /// Set along with `wanted`, for a wait that holds the lock.
    event: OwnedHandle,
}

impl<T> Shared<T> {
    fn let_go(&self) {
        self.wanted.store(true, Ordering::SeqCst);
        // SAFETY: a valid event owned by self.
        if let Err(err) = unsafe { SetEvent(self.event.0) } {
            log::debug!("could not wake the user of a wanted drive: {err}");
        }
        drop(self.held.lock().take());
    }
}

impl<T: Send> Lent<T> {
    /// Keeps `held` until the volume that `on`, one of its handles, belongs to is wanted back.
    pub(crate) fn new(held: T, on: HANDLE) -> windows::core::Result<Self> {
        // SAFETY: a plain unnamed manual-reset event, closed by OwnedHandle.
        let event = OwnedHandle(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?);
        let shared = Arc::new(Shared {
            held: Mutex::new(Some(held)),
            wanted: AtomicBool::new(false),
            event,
        });
        let notify = register(&shared, on);
        Ok(Self { notify, shared })
    }

    /// Why Windows won't ask for the volume, when it couldn't be registered for that.
    pub(crate) fn registered(&self) -> windows::core::Result<()> {
        self.notify.as_ref().map(|_| ()).map_err(Clone::clone)
    }

    /// Runs `f` on what is held. `None` once it is given up. Not to be called from within `f`.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        if self.shared.wanted.load(Ordering::SeqCst) {
            return None;
        }
        self.shared.held.lock().as_mut().map(f)
    }

    /// Set once the volume is wanted: what waits inside [`Self::with`] is to stop then.
    pub(crate) fn asked(&self) -> HANDLE {
        self.shared.event.0
    }
}

fn register<T: Send>(
    shared: &Arc<Shared<T>>,
    on: HANDLE,
) -> windows::core::Result<Owned<HCMNOTIFICATION>> {
    let filter = CM_NOTIFY_FILTER {
        cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
        FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE,
        u: CM_NOTIFY_FILTER_0 {
            DeviceHandle: CM_NOTIFY_FILTER_0_1 { hTarget: on },
        },
        ..Default::default()
    };
    let mut notify = HCMNOTIFICATION::default();
    // SAFETY: filter lives through the call, and `shared` until the registration is gone, which
    // `Lent` drops first.
    let result = unsafe {
        CM_Register_Notification(
            &raw const filter,
            Some(Arc::as_ptr(shared).cast()),
            Some(notice::<T>),
            &raw mut notify,
        )
    };
    if result != CR_SUCCESS {
        // SAFETY: only maps a number.
        let code = unsafe { CM_MapCrToWin32Err(result, ERROR_GEN_FAILURE.0) };
        return Err(windows::core::Error::from_hresult(
            WIN32_ERROR(code).to_hresult(),
        ));
    }
    // SAFETY: a new registration that only the caller holds.
    Ok(unsafe { Owned::new(notify) })
}

/// Whether the volume has to be let go of for `action` (`custom`: which event of its own the
/// volume sent, with [`CM_NOTIFY_ACTION_DEVICECUSTOMEVENT`]).
fn wants_it(action: CM_NOTIFY_ACTION, custom: Option<GUID>) -> bool {
    match action {
        CM_NOTIFY_ACTION_DEVICEQUERYREMOVE
        | CM_NOTIFY_ACTION_DEVICEREMOVEPENDING
        | CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE => true,
        CM_NOTIFY_ACTION_DEVICECUSTOMEVENT => custom
            .is_some_and(|guid| guid == GUID_IO_VOLUME_LOCK || guid == GUID_IO_VOLUME_DISMOUNT),
        _ => false,
    }
}

/// Called by Windows on a thread of its own. Never refuses.
unsafe extern "system" fn notice<T: Send>(
    _notify: HCMNOTIFICATION,
    context: *const core::ffi::c_void,
    action: CM_NOTIFY_ACTION,
    data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    let custom = (action == CM_NOTIFY_ACTION_DEVICECUSTOMEVENT && !data.is_null())
        // SAFETY: checked for null; Windows passes the event's data, valid during the call.
        .then(|| unsafe { &*data })
        // SAFETY: for this action the data is a device handle's.
        .map(|data| unsafe { data.u.DeviceHandle.EventGuid });
    if wants_it(action, custom) {
        // SAFETY: the pointer given to `register`, valid until the registration is gone.
        unsafe { &*context.cast::<Shared<T>>() }.let_go();
    }
    ERROR_SUCCESS.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::Win32::UI::WindowsAndMessaging::GUID_IO_VOLUME_LOCK_FAILED;

    /// What is held says when it is dropped.
    struct Held(flume::Sender<()>);

    impl Drop for Held {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    fn temp_dir_handle() -> (tempfile::TempDir, OwnedHandle) {
        use std::os::windows::fs::OpenOptionsExt as _;
        use std::os::windows::io::IntoRawHandle as _;
        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(dir.path())
            .unwrap();
        (dir, OwnedHandle(HANDLE(file.into_raw_handle())))
    }

    #[test]
    fn a_wanted_drive_is_let_go_of_before_the_answer() {
        let (_dir, handle) = temp_dir_handle();
        let (dropped, drops) = flume::unbounded();
        let lent = Lent::new(Held(dropped), handle.0).unwrap();
        lent.registered().unwrap();
        assert_eq!(lent.with(|_| 1), Some(1));

        // In use, by something that waits until it is asked to stop.
        let shared = Arc::clone(&lent.shared);
        std::thread::scope(|scope| {
            let (inside, entered) = flume::bounded(1);
            let asker = scope.spawn(move || {
                entered.recv().unwrap();
                shared.let_go();
            });
            lent.with(|_| {
                inside.send(()).unwrap();
                // SAFETY: a valid event that outlives the wait.
                let woke = unsafe { WaitForSingleObject(lent.asked(), 10_000) };
                assert_eq!(woke.0, 0, "asked to stop");
                assert!(drops.is_empty(), "not closed while it is used");
            });
            asker.join().unwrap();
        });
        drops
            .recv_timeout(Duration::ZERO)
            .expect("closed by the time Windows gets its answer");
        assert_eq!(lent.with(|_| 1), None);
    }

    #[test]
    fn only_a_removal_a_lock_and_a_dismount_want_the_drive() {
        let custom = |guid| wants_it(CM_NOTIFY_ACTION_DEVICECUSTOMEVENT, Some(guid));
        assert!(wants_it(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, None));
        assert!(custom(GUID_IO_VOLUME_LOCK));
        assert!(custom(GUID_IO_VOLUME_DISMOUNT));
        assert!(!custom(GUID_IO_VOLUME_LOCK_FAILED));
        assert!(!wants_it(CM_NOTIFY_ACTION_DEVICECUSTOMEVENT, None));
    }
}
