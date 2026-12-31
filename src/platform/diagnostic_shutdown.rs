use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, SyncSender},
    time::Duration,
};

/// Disconnect the queue and give the writer a bounded window to finish. Never join it.
pub(super) fn drain<T>(
    sender: Option<SyncSender<T>>,
    done: Receiver<()>,
    timeout: Duration,
) -> Result<(), RecvTimeoutError> {
    drop(sender);
    done.recv_timeout(timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread};

    #[test]
    fn immediate_close_drains_terminal_rows_in_order() {
        let (tx, rx) = mpsc::sync_channel(3);
        let (complete, done) = mpsc::channel();
        let expected = ["recording_result", "live_summary final=true", "job_stop"];
        for row in expected {
            assert!(tx.try_send(row).is_ok());
        }
        let writer = thread::spawn(move || {
            assert_eq!(rx.into_iter().collect::<Vec<_>>(), expected);
            assert!(complete.send(()).is_ok());
        });
        assert_eq!(drain(Some(tx), done, Duration::from_secs(1)), Ok(()));
        assert!(writer.join().is_ok());
    }

    #[test]
    fn close_drains_queue_during_writer_cooldown() {
        use crate::core::diagnostics::Recovery;
        use std::{io, sync::atomic::AtomicU64, time::Instant};

        let (tx, rx) = mpsc::sync_channel(2);
        let (complete, done) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let writer = thread::spawn(move || {
            let dropped = AtomicU64::new(0);
            let now = Instant::now();
            let mut recovery = Recovery::default();
            assert!(recovery.write(now, &dropped, |_| Err(io::ErrorKind::WriteZero.into())));
            assert!(ready.send(()).is_ok());
            for () in rx {
                assert!(!recovery.write(now, &dropped, |_| panic!("sink is cooling down")));
            }
            assert_eq!(dropped.into_inner(), 3);
            assert!(complete.send(()).is_ok());
        });
        assert_eq!(started.recv(), Ok(()));
        assert!(tx.try_send(()).is_ok());
        assert!(tx.try_send(()).is_ok());
        assert_eq!(drain(Some(tx), done, Duration::from_millis(250)), Ok(()));
        assert!(writer.join().is_ok());
    }

    #[test]
    fn close_times_out_while_writer_cannot_finish() {
        let (tx, rx) = mpsc::sync_channel(1);
        let (complete, done) = mpsc::channel();
        let (unblock, blocked) = mpsc::channel();
        assert!(tx.try_send("job_stop").is_ok());
        let writer = thread::spawn(move || {
            assert_eq!(blocked.recv(), Ok(()));
            assert_eq!(rx.into_iter().collect::<Vec<_>>(), ["job_stop"]);
            assert!(complete.send(()).is_err());
        });
        assert_eq!(
            drain(Some(tx), done, Duration::from_millis(10)),
            Err(RecvTimeoutError::Timeout)
        );
        assert!(unblock.send(()).is_ok());
        assert!(writer.join().is_ok());
    }
}
