//! Keep machine-readable events separate from the wrapped command's streams.
use crate::Result;
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
};

pub(super) enum Events {
    Human,
    Stderr,
    Dedicated {
        file: File,
        written: u64,
        limit: u64,
    },
    Failed {
        dedicated: bool,
    },
}

impl Events {
    pub(super) fn open(
        path: Option<&Path>,
        json: bool,
        initial: impl FnOnce() -> Value,
    ) -> Result<Self> {
        let Some(path) = path else {
            return Ok(if json { Self::Stderr } else { Self::Human });
        };
        let limit = file_size_limit()?;
        if limit != u64::MAX && initial().to_string().len() as u64 >= limit {
            return Err(format!(
                "events file {path:?} cannot fit the initial record under the {limit} byte file size limit"
            ).into());
        }

        // Create exclusively, with no inherited writer and no truncation of
        // another run's stream. A failed open must precede admission/spawn.
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(path)
            .map_err(|err| format!("cannot create events file {path:?} ({err})"))?;
        check_space(&file, path)
            .map_err(|err| format!("cannot write events file {path:?} ({err})"))?;
        Ok(Self::Dedicated {
            file,
            written: 0,
            limit,
        })
    }

    pub(super) fn check_start(&self, pending: impl FnOnce() -> Vec<Value>) -> Result<()> {
        match self {
            Self::Failed { dedicated: true } => {
                Err("cannot write events file before starting command".into())
            }
            Self::Dedicated { written, limit, .. }
                if *limit != u64::MAX
                    && pending()
                        .iter()
                        .map(|v| v.to_string().len() as u64 + 1)
                        .sum::<u64>()
                        > limit - written =>
            {
                Err("events file cannot fit the summary after initial sampling".into())
            }
            _ => Ok(()),
        }
    }

    pub(super) fn emit(&mut self, event: Value) {
        let mut line = event.to_string();
        line.push('\n');
        let result = match self {
            Self::Stderr => std::io::stderr().lock().write_all(line.as_bytes()),
            Self::Dedicated {
                file,
                written,
                limit,
            } => {
                if line.len() as u64 > *limit - *written {
                    Err(io::ErrorKind::FileTooLarge.into())
                } else {
                    let result = file.write_all(line.as_bytes());
                    if result.is_ok() {
                        *written += line.len() as u64;
                    } else {
                        // A short write must not leave a partial JSON record.
                        let _ = file.set_len(*written);
                    }
                    result
                }
            }
            Self::Failed { .. } | Self::Human => return,
        };
        if let Err(error) = result {
            // A full disk must not interrupt the foreground build or replace
            // its exit status. Never mix subsequent events into child logs.
            *self = Self::Failed {
                dedicated: matches!(self, Self::Dedicated { .. }),
            };
            let _ = writeln!(std::io::stderr(), "rba: event output incomplete ({error})");
        }
    }
}

// A zero-byte limit still allows creating an empty file. Check the limit
// before writing so SIGXFSZ cannot replace the child's exit status.
#[cfg(unix)]
fn file_size_limit() -> io::Result<u64> {
    let mut size = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes to a valid rlimit owned by this call.
    if unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, &mut size) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast, reason = "rlim_t can be 32-bit on Unix")]
    let bytes = size.rlim_cur as u64;
    Ok(if size.rlim_cur == libc::RLIM_INFINITY {
        u64::MAX
    } else {
        bytes
    })
}

#[cfg(not(unix))]
fn file_size_limit() -> io::Result<u64> {
    Ok(u64::MAX)
}

fn check_space(_file: &File, path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // Reserve the first block without making probe bytes visible to
        // readers. Some filesystems support creation even when out of space.
        // SAFETY: the descriptor belongs to this live, newly created file.
        if unsafe { libc::fallocate(_file.as_raw_fd(), libc::FALLOC_FL_KEEP_SIZE, 0, 1) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if !matches!(
            err.raw_os_error(),
            Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL | libc::EPERM)
        ) {
            return Err(err);
        }
    }
    // Filesystems without preallocation can only give an advisory reading.
    let stats = fs2::statvfs(path)?;
    if stats.total_space() > 0 && stats.available_space() == 0 {
        return Err(io::ErrorKind::StorageFull.into());
    }
    Ok(())
}
