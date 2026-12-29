use crate::ffi::{OsStr, OsString};
use crate::{fmt, io};

pub struct Env;

impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Env")
    }
}

impl Iterator for Env {
    type Item = (OsString, OsString);
    fn next(&mut self) -> Option<(OsString, OsString)> {
        None
    }
}

pub fn env() -> Env {
    Env
}

pub fn getenv(name: &OsStr) -> Option<OsString> {
    let value = match name.to_str()? {
        "HOME" => "/Users/you",
        "XDG_CONFIG_HOME" => "/.arke/config",
        "XDG_STATE_HOME" => "/.arke/state",
        "XDG_CACHE_HOME" => "/.arke/cache",
        _ => return None,
    };
    Some(OsString::from(value))
}

pub unsafe fn setenv(_: &OsStr, _: &OsStr) -> io::Result<()> {
    Err(io::const_error!(io::ErrorKind::Unsupported, "cannot set env vars on this platform"))
}

pub unsafe fn unsetenv(_: &OsStr) -> io::Result<()> {
    Err(io::const_error!(io::ErrorKind::Unsupported, "cannot unset env vars on this platform"))
}
