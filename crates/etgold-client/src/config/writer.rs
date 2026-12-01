//! Background `etconfig.cfg` writer thread.

use std::path::PathBuf;
use std::sync::{Mutex, mpsc};

use tracing::{debug, warn};

use crate::cmd::write_file_in;

/// Atomic `etconfig.cfg` write request for the background writer thread.
pub(super) struct ConfigWriteJob {
    pub(super) dir: PathBuf,
    pub(super) rel: String,
    pub(super) text: String,
}

enum ConfigWriterMsg {
    Write(ConfigWriteJob),
    Flush(mpsc::SyncSender<()>),
}

pub(super) fn execute_config_write(job: &ConfigWriteJob) -> bool {
    match write_file_in(&job.dir, &job.rel, &job.text) {
        Ok(path) => {
            debug!(path = %path.display(), "Wrote config");
            true
        }
        Err(err) => {
            warn!("Couldn't write {}: {err}", job.rel);
            false
        }
    }
}

fn run_config_writer(rx: mpsc::Receiver<ConfigWriterMsg>) {
    while let Ok(msg) = rx.recv() {
        match msg {
            ConfigWriterMsg::Write(mut job) => {
                // Coalesce back-to-back writes already queued for the same file, stopping at
                // a flush barrier or a write to a different path.
                let mut pending_flush: Option<mpsc::SyncSender<()>> = None;
                let mut next_job: Option<ConfigWriteJob> = None;
                while let Ok(queued) = rx.try_recv() {
                    match queued {
                        ConfigWriterMsg::Write(newer)
                            if newer.dir == job.dir && newer.rel == job.rel =>
                        {
                            job = newer;
                        }
                        ConfigWriterMsg::Write(other) => {
                            next_job = Some(other);
                            break;
                        }
                        ConfigWriterMsg::Flush(ack) => {
                            pending_flush = Some(ack);
                            break;
                        }
                    }
                }
                execute_config_write(&job);
                if let Some(other) = next_job {
                    execute_config_write(&other);
                }
                if let Some(ack) = pending_flush {
                    let _ = ack.send(());
                }
            }
            ConfigWriterMsg::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
}

/// Lightweight background writer thread (`etgold-config`) mirroring `etgold-logfile` in
/// [`crate::logging`]: spawned lazily on the first async write and joined cleanly on [`Drop`].
#[derive(Debug, Default)]
pub(super) struct ConfigWriter {
    tx: Option<Mutex<mpsc::Sender<ConfigWriterMsg>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ConfigWriter {
    pub(super) fn enqueue(&mut self, job: ConfigWriteJob) -> Result<(), ConfigWriteJob> {
        if self.tx.is_none() {
            let (tx, rx) = mpsc::channel::<ConfigWriterMsg>();
            match std::thread::Builder::new()
                .name("etgold-config".to_owned())
                .spawn(move || run_config_writer(rx))
            {
                Ok(handle) => {
                    self.tx = Some(Mutex::new(tx));
                    self.handle = Some(handle);
                }
                Err(err) => {
                    warn!("Couldn't spawn etgold-config writer thread: {err}");
                    return Err(job);
                }
            }
        }
        let send_result = {
            let Some(tx) = &self.tx else {
                return Err(job);
            };
            let Ok(guard) = tx.lock() else {
                return Err(job);
            };
            guard.send(ConfigWriterMsg::Write(job))
        };
        match send_result {
            Ok(()) => Ok(()),
            Err(mpsc::SendError(ConfigWriterMsg::Write(job))) => {
                self.tx = None;
                self.handle = None;
                Err(job)
            }
            Err(mpsc::SendError(ConfigWriterMsg::Flush(_))) => unreachable!(),
        }
    }

    pub(super) fn flush(&mut self) {
        let Some(tx) = &self.tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if tx
            .lock()
            .is_ok_and(|tx| tx.send(ConfigWriterMsg::Flush(ack_tx)).is_ok())
        {
            let _ = ack_rx.recv();
        }
    }
}

impl Drop for ConfigWriter {
    fn drop(&mut self) {
        // Dropping the sender lets the writer thread finish queued writes and exit cleanly.
        self.tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
