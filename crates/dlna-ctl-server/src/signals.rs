//! Catches the signals that end a program, so that the music stops first.

use std::io;

/// From now on, `SIGINT`, `SIGTERM` and `SIGHUP` do not end the program. The
/// first one calls `react`. A closed terminal sends `SIGHUP`.
pub fn watch(react: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let signals = {
        // The signals must be caught before this function returns.
        let _guard = runtime.enter();
        Signals::new()?
    };
    std::thread::Builder::new()
        .name("signals".to_string())
        .spawn(move || {
            runtime.block_on(signals.wait());
            react();
            // The runtime stays, so that a second signal has no effect.
            runtime.block_on(std::future::pending::<()>());
        })?;
    Ok(())
}

#[cfg(unix)]
struct Signals([tokio::signal::unix::Signal; 3]);

#[cfg(unix)]
impl Signals {
    fn new() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};

        Ok(Self([
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
            signal(SignalKind::hangup())?,
        ]))
    }

    async fn wait(self) {
        let [mut interrupt, mut terminate, mut hangup] = self.0;
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
        }
    }
}

#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    #[expect(clippy::unnecessary_wraps, reason = "the same as on Unix")]
    fn new() -> io::Result<Self> {
        Ok(Self)
    }

    async fn wait(self) {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::{Command, id};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_signal_does_not_end_the_program() {
        for signal in ["-HUP", "-TERM", "-INT"] {
            let (sender, caught) = mpsc::channel();
            watch(move || sender.send(()).unwrap()).unwrap();
            // The second one comes while the program stops the music.
            for _ in 0..2 {
                let mut kill = Command::new("kill");
                let status = kill.args([signal, &id().to_string()]).status();
                assert!(status.unwrap().success());
            }
            let result = caught.recv_timeout(Duration::from_secs(5));
            assert_eq!(result, Ok(()), "{signal}");
        }
    }
}
