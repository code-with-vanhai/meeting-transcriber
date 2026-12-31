//! Best-effort local diagnostics. Only the detached writer touches the log files.
use crate::core::diagnostics::{expired, line, offer, Day, Recovery};
pub(super) use crate::core::diagnostics::{Changes, Field};
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
        Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::{
        SystemInformation::OSVERSIONINFOW,
        Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx},
    },
};

const REPARSE: u32 = 0x400;
const OPEN_REPARSE: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
static TX: Mutex<Option<SyncSender<Entry>>> = Mutex::new(None);
static FAILED: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn sender() -> std::sync::MutexGuard<'static, Option<SyncSender<Entry>>> {
    TX.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Entry {
    at: SystemTime,
    session: u64,
    body: String,
}

pub(super) fn session() -> u64 {
    NEXT.fetch_add(1, Relaxed)
}
pub(super) fn available() -> bool {
    sender().is_some()
}
pub(super) fn take_failure() -> bool {
    FAILED.swap(false, Relaxed)
}
pub(super) fn event(session: u64, body: fmt::Arguments<'_>) {
    let tx = sender().clone();
    if let Some(tx) = tx {
        offer(
            &tx,
            Entry {
                at: SystemTime::now(),
                session,
                body: body.to_string(),
            },
            &DROPPED,
        );
    }
}

pub(super) fn error_code(error: &io::Error) -> i32 {
    error
        .raw_os_error()
        .or_else(|| {
            error
                .get_ref()
                .and_then(|source| source.downcast_ref::<windows::core::Error>())
                .map(|source| source.code().0)
        })
        .unwrap_or(0)
}

pub(super) fn error_kind(error: Option<&io::Error>) -> impl fmt::Display {
    let kind = error.map(io::Error::kind);
    std::fmt::from_fn(move |f| match kind {
        Some(kind) => write!(f, "{kind:?}"),
        None => f.write_str("none"),
    })
}

pub(super) fn start() -> Receiver<()> {
    let (tx, rx) = mpsc::sync_channel(256);
    let (complete, done) = mpsc::channel();
    // Publish before a failing startup can clear the sender.
    let mut slot = sender();
    if thread::Builder::new()
        .name("daily-diagnostics".into())
        .spawn(move || {
            let result = Writer::open().map(|mut writer| {
                let mut version = OSVERSIONINFOW {
                    dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
                    ..Default::default()
                };
                // SAFETY: RtlGetVersion writes the initialized OSVERSIONINFOW.
                let build = if unsafe { RtlGetVersion(&mut version) } >= 0 {
                    version.dwBuildNumber
                } else {
                    0
                };
                let first = Entry {
                    at: SystemTime::now(),
                    session: 0,
                    body: format!(
                        "event=app_start version={} build_commit={} windows_build={build}",
                        env!("CARGO_PKG_VERSION"),
                        option_env!("MT_BUILD_COMMIT").unwrap_or("unknown")
                    ),
                };
                let mut recovery = Recovery::default();
                for entry in std::iter::once(first).chain(rx) {
                    if recovery.write(Instant::now(), &DROPPED, |lost| {
                        let result = writer.append(entry, lost);
                        if result.is_err() {
                            writer.file = None;
                        }
                        result
                    }) {
                        FAILED.store(true, Relaxed);
                    }
                }
            });
            if result.is_err() {
                sender().take();
                FAILED.store(true, Relaxed);
            }
            let _ = complete.send(());
        })
        .is_ok()
    {
        *slot = Some(tx);
    } else {
        FAILED.store(true, Relaxed);
    }
    done
}

pub(super) fn shutdown(done: Receiver<()>) {
    let sender = sender().take();
    let _ = super::super::diagnostic_shutdown::drain(sender, done, Duration::from_millis(250));
}

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(version: *mut OSVERSIONINFOW) -> i32;
}

struct Writer {
    folder: PathBuf,
    _guard: File,
    instance: String,
    file: Option<(Day, File)>,
}
impl Writer {
    fn open() -> io::Result<Self> {
        let folder = std::env::current_exe()?.with_file_name("logs");
        match fs::create_dir(&folder) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        // Deny rename/delete of the directory while its children are addressed by path.
        let guard = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(OPEN_REPARSE | BACKUP_SEMANTICS)
            .open(&folder)?;
        let meta = guard.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE != 0 {
            return Err(io::Error::other("invalid log directory"));
        }
        let now = SystemTime::now();
        let (today, _) = local_time(now)?;
        cleanup(&folder, today);
        let instance = format!(
            "{}-{}",
            std::process::id(),
            now.duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let file = Self::open_day(&folder, today)?;
        Ok(Self {
            folder,
            _guard: guard,
            instance,
            file: Some((today, file)),
        })
    }

    fn open_day(folder: &Path, day: Day) -> io::Result<File> {
        // FILE_APPEND_DATA without FILE_WRITE_DATA makes positioning atomic across instances.
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .access_mode(0x84)
            .share_mode(7)
            .custom_flags(OPEN_REPARSE)
            .open(folder.join(format!("{day}.log")))?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.file_attributes() & REPARSE != 0 {
            return Err(io::Error::other("invalid log file"));
        }
        Ok(file)
    }

    fn append(&mut self, entry: Entry, dropped: u64) -> io::Result<()> {
        let (day, stamp) = local_time(entry.at)?;
        if self.file.as_ref().is_none_or(|(open, _)| *open != day) {
            self.file = Some((day, Self::open_day(&self.folder, day)?));
        }
        if let Some((_, file)) = &mut self.file {
            let body = if dropped == 0 {
                entry.body
            } else {
                format!("{} dropped={dropped}", entry.body)
            };
            let row = line(&stamp, &self.instance, entry.session, &body);
            // One synchronous, unbuffered append per row. Do not retry a partial write.
            if file.write(row.as_bytes())? != row.len() {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }
}

fn cleanup(folder: &Path, today: Day) {
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| expired(name, today))
                && fs::symlink_metadata(entry.path())
                    .is_ok_and(|m| m.is_file() && m.file_attributes() & REPARSE == 0)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn local_time(at: SystemTime) -> io::Result<(Day, String)> {
    let ticks = 116_444_736_000_000_000_u64
        + (at.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() / 100) as u64;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: Both output buffers are writable; UTC is initialized before conversion.
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).map_err(io::Error::other)?;
        SystemTimeToTzSpecificLocalTimeEx(None, &utc, &mut local).map_err(io::Error::other)?;
    }
    let day = |t: &SYSTEMTIME| {
        Day::new(t.wYear, t.wMonth, t.wDay).ok_or_else(|| io::Error::other("invalid date"))
    };
    let date = day(&local)?;
    let minutes = |t: SYSTEMTIME| i32::from(t.wHour) * 60 + i32::from(t.wMinute);
    let bias = (date.ordinal() - day(&utc)?.ordinal()) * 1440 + minutes(local) - minutes(utc);
    let n = bias.unsigned_abs();
    Ok((
        date,
        format!(
            "{date}T{:02}:{:02}:{:02}.{:03}{}{:02}:{:02}",
            local.wHour,
            local.wMinute,
            local.wSecond,
            local.wMilliseconds,
            if bias < 0 { '-' } else { '+' },
            n / 60,
            n % 60
        ),
    ))
}
