//! Unix signal handling for the HTTP server.
use std::{io, mem::MaybeUninit, task::Poll};
use tokio::signal::unix::{Signal, SignalKind, signal};

fn ignored(kind: SignalKind) -> io::Result<bool> {
    let mut old = MaybeUninit::<libc::sigaction>::uninit();
    // SAFETY: A null action only queries the disposition. old is writable and
    // properly aligned. Read only the handler field after a successful query.
    unsafe {
        if libc::sigaction(kind.as_raw_value(), std::ptr::null(), old.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((*old.as_ptr()).sa_sigaction == libc::SIG_IGN)
    }
}

fn set_disposition(sig: i32, ignore: bool) -> io::Result<()> {
    let mut action = MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: The action has an empty mask and no flags on our Unix targets.
    // Install only SIG_IGN or SIG_DFL, with no callback or old-action output.
    unsafe {
        (*action.as_mut_ptr()).sa_sigaction = if ignore { libc::SIG_IGN } else { libc::SIG_DFL };
        if libc::sigaction(sig, action.as_ptr(), std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn raise(kind: SignalKind) -> io::Result<()> {
    // SAFETY: This is a valid Unix signal for the current process. No
    // pointers or user callbacks are supplied to libc.
    if unsafe { libc::raise(kind.as_raw_value()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub struct Signals {
    handlers: Vec<(SignalKind, Signal)>,
    ignored_term: bool,
}

impl Signals {
    pub fn for_server() -> io::Result<Self> {
        // Uvicorn captures INT and TERM even if the shell ignored them.
        // HUP retains its inherited disposition.
        let ignored_term = ignored(SignalKind::terminate())?;
        let mut handlers = Vec::new();
        for kind in [SignalKind::interrupt(), SignalKind::terminate()] {
            handlers.push((kind, signal(kind)?));
        }
        Ok(Self {
            handlers,
            ignored_term,
        })
    }

    pub async fn drain(
        &mut self,
        mut stop: Option<SignalKind>,
        requests: impl Future<Output = io::Result<()>>,
    ) -> io::Result<Option<SignalKind>> {
        use tokio::time::{Duration, Instant, sleep_until};

        // Python's synchronous SMTP send blocks the event loop. Even a
        // forced shutdown lets the handler write its response before the
        // server exits (uvicorn/server.py:293 gives connections 100 ms).
        let deadline = Instant::now() + Duration::from_secs(10);
        let finish_sends = crate::notifications::wait_for_smtp(deadline);
        tokio::pin!(requests, finish_sends);
        let mut forced = false;
        loop {
            tokio::select! {
                biased;
                sig = self.recv() => {
                    // Uvicorn 0.56 forces exit only on INT during shutdown.
                    // asyncio's first re-raised INT cancels the main task but
                    // still lets an earlier TERM terminate the process.
                    if sig == SignalKind::interrupt() && stop.is_some() {
                        forced = true;
                    } else {
                        stop = Some(sig);
                    }
                }
                _ = sleep_until(deadline), if !forced => forced = true,
                _ = &mut finish_sends, if forced => break,
                result = &mut requests => {
                    result?;
                    break;
                }
            }
        }
        Ok(stop)
    }

    pub fn finish_shutdown(&self, sig: SignalKind) -> io::Result<()> {
        // Uvicorn restores the old handlers before re-raising and catches
        // KeyboardInterrupt. An inherited ignored TERM also returns normally.
        if sig == SignalKind::interrupt() || (sig == SignalKind::terminate() && self.ignored_term) {
            return Ok(());
        }
        set_disposition(sig.as_raw_value(), false)?;
        // As PID 1 in a Linux container the default TERM action can be
        // ignored. Uvicorn returns normally if raise_signal succeeds there.
        raise(sig)
    }

    pub async fn recv(&mut self) -> SignalKind {
        std::future::poll_fn(|cx| {
            for (kind, signal) in &mut self.handlers {
                if let Poll::Ready(Some(())) = signal.poll_recv(cx) {
                    return Poll::Ready(*kind);
                }
            }
            Poll::Pending
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;
    use std::time::Duration;
    use tokio::time::timeout;

    // From uvicorn.run and hr_leave_mcp.main with an incomplete POST.
    // Re-exec so that signal dispositions are inherited from a launcher.
    #[tokio::test]
    async fn shutdown_with_a_request_in_flight() -> Result<(), Box<dyn std::error::Error>> {
        const ROLE: &str = "HR_LEAVE_SIGNAL_TEST_ROLE";
        const CASE: &str = "HR_LEAVE_SIGNAL_TEST_CASE";
        const WAIT: Duration = Duration::from_secs(10);
        let (int, term, hup) = (
            SignalKind::interrupt(),
            SignalKind::terminate(),
            SignalKind::hangup(),
        );
        // First, second, inherited ignored HUP, terminating signal, request finished.
        let cases = [
            (term, Some(int), false, Some(libc::SIGTERM), false),
            (int, Some(term), false, Some(libc::SIGTERM), true),
            (term, Some(term), false, Some(libc::SIGTERM), true),
            (int, Some(int), false, None, false),
            (int, None, false, None, true),
            (hup, None, false, Some(libc::SIGHUP), false),
            (term, Some(hup), false, Some(libc::SIGHUP), false),
            (term, None, true, Some(libc::SIGTERM), true),
        ];
        let mut command = Command::new(std::env::current_exe()?);
        command.args([
            "--exact",
            "signals::tests::shutdown_with_a_request_in_flight",
            "--nocapture",
        ]);
        if let Ok(role) = std::env::var(ROLE) {
            let (first, second, ignore_hup, _, _) = cases[std::env::var(CASE)?.parse::<usize>()?];
            if role == "launcher" {
                set_disposition(libc::SIGHUP, ignore_hup)?;
                set_disposition(libc::SIGINT, false)?;
                set_disposition(libc::SIGTERM, false)?;
                return Err(command.env(ROLE, "server").exec().into());
            }
            assert_eq!(ignored(hup)?, ignore_hup);
            let mut signals = Signals::for_server()?;
            assert_eq!(ignored(hup)?, ignore_hup);
            raise(first)?;
            let received = timeout(WAIT, signals.recv()).await?;
            assert_eq!(received, first);
            let stop = signals
                .drain(Some(received), async {
                    if let Some(next) = second {
                        // HUP must keep its default disposition during the drain.
                        // A second listener for INT/TERM keeps the request open
                        // until the signal arrives without a timing threshold.
                        if next == hup {
                            raise(hup)?;
                            return Err(io::Error::other("HUP was intercepted"));
                        }
                        let mut observed = signal(next)?;
                        raise(next)?;
                        observed.recv().await;
                        tokio::task::yield_now().await;
                    }
                    println!("\ncompleted");
                    Ok(())
                })
                .await?;
            signals.finish_shutdown(stop.ok_or("missing shutdown signal")?)?;
            return Ok(());
        }

        for (i, (_, _, _, expected, complete)) in cases.into_iter().enumerate() {
            let output = command
                .env(ROLE, "launcher")
                .env(CASE, i.to_string())
                .output()?;
            let stdout = String::from_utf8(output.stdout)?;
            assert_eq!(
                stdout.lines().any(|line| line == "completed"),
                complete,
                "case {i}"
            );
            assert_eq!(output.status.signal(), expected, "case {i}");
            if expected.is_none() {
                assert!(output.status.success(), "case {i}");
            }
        }
        Ok(())
    }
}
