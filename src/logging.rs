//! Logging to a file in the config directory, and a panic hook that writes
//! the panic there before the process aborts. Release builds strip symbols
//! and abort on panic, so this log is the only record a user can send.
//!
//! `SHOKAI_LOG` sets the filter, as `RUST_LOG` would: `SHOKAI_LOG=debug`.

use std::fs;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

/// Starts logging. Keep the guard alive for the life of the program; it
/// flushes the file when dropped. `quiet` keeps the terminal to warnings
/// and errors, for the command line, whose output is its own.
pub fn init(quiet: bool) -> Option<WorkerGuard> {
    let filter = EnvFilter::try_from_env("SHOKAI_LOG").unwrap_or_else(|_| EnvFilter::new("info"));

    let file = crate::paths::log_dir().and_then(|dir| {
        fs::create_dir_all(&dir).ok()?;
        rolling::Builder::new()
            .rotation(rolling::Rotation::DAILY)
            .filename_prefix("shokai")
            .filename_suffix("log")
            .max_log_files(5)
            .build(&dir)
            .ok()
    });

    let guard =
        match file {
            Some(file) => {
                let (writer, guard) = tracing_appender::non_blocking(file);
                tracing_subscriber::registry()
                    .with(filter)
                    .with(
                        tracing_subscriber::fmt::layer()
                            .with_ansi(false)
                            .with_writer(
                                writer.and(std::io::stderr.with_max_level(stderr_level(quiet))),
                            ),
                    )
                    .init();
                Some(guard)
            }
            None => {
                tracing_subscriber::registry()
                    .with(filter)
                    .with(tracing_subscriber::fmt::layer().with_writer(
                        std::io::stderr.with_max_level(if quiet {
                            tracing::Level::WARN
                        } else {
                            tracing::Level::TRACE
                        }),
                    ))
                    .init();
                None
            }
        };

    install_panic_hook();
    guard
}

/// Debug builds echo everything to the terminal; release builds only what
/// went wrong.
fn stderr_level(quiet: bool) -> tracing::Level {
    if cfg!(debug_assertions) && !quiet {
        tracing::Level::TRACE
    } else {
        tracing::Level::WARN
    }
}

fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".into());
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        tracing::error!(%location, "panic: {message}");
        default(info);
    }));
}
