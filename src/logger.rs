use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use log::{Level, LevelFilter, Log, Metadata, Record};

struct FileLogger {
    file: Mutex<Option<File>>,
    last_error: Mutex<Option<String>>,
}

static LOGGER: FileLogger = FileLogger {
    file: Mutex::new(None),
    last_error: Mutex::new(None),
};

static INSTALLED: AtomicBool = AtomicBool::new(false);

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= Level::Info
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let message = record.args().to_string();
        if record.level() == Level::Error {
            *self
                .last_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
        }
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = file.as_mut() {
            let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");

            let _ = writeln!(
                file,
                "[{time}] [{}] [{}] {message}",
                record.level(),
                record.target()
            );
        }
    }

    fn flush(&self) {
        if let Some(file) = self
            .file
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            let _ = file.flush();
        }
    }
}

pub fn install(save_path: &Path) {
    if !INSTALLED.load(Ordering::Acquire) {
        if log::set_logger(&LOGGER).is_err() {
            return;
        }
        log::set_max_level(LevelFilter::Info);
        INSTALLED.store(true, Ordering::Release);
    }

    *LOGGER
        .last_error
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    let dir = save_path.join("logs");
    let file = fs::create_dir_all(&dir).and_then(|()| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("latest.log"))
    });
    *LOGGER.file.lock().unwrap_or_else(PoisonError::into_inner) = file.ok();
}

pub fn close() {
    if INSTALLED.load(Ordering::Acquire) {
        LOGGER.flush();
        *LOGGER.file.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

pub fn last_error() -> Option<String> {
    LOGGER
        .last_error
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}
