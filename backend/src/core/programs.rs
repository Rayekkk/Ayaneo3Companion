// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Other programs, with a time limit and the system's libraries (`dk::process::run`). A test answers in their place.

use std::process::Stdio;
use std::time::Duration;

use dk::Error;
use dk::process::{Options, Output};

#[cfg(test)]
use std::sync::{Arc, Mutex};

/// Runs programs; clones are the same.
#[derive(Clone, Default)]
pub struct Programs(#[cfg(test)] Option<Arc<Mutex<Fake>>>);

/// A program that runs beside the work that started it ([`Programs::start`]); it ends with this value, and with the
/// plugin.
pub enum Started {
    /// The system's.
    Real(Box<tokio::process::Child>),
    /// A test's: whether it has ended by itself, and where its stop is written down.
    #[cfg(test)]
    Fake(bool, Programs),
}

impl Started {
    /// Whether it has ended by itself.
    pub fn ended(&mut self) -> bool {
        match self {
            Self::Real(child) => !matches!(child.try_wait(), Ok(None)),
            #[cfg(test)]
            Self::Fake(ended, _) => *ended,
        }
    }

    /// End it and wait until it has (2 s at most).
    pub async fn stop(self) {
        match self {
            Self::Real(mut child) => {
                let _ = tokio::time::timeout(Duration::from_secs(2), child.kill()).await;
            }
            #[cfg(test)]
            Self::Fake(_, programs) => {
                let fake = programs.0.expect("a fake");
                fake.lock().unwrap().ran.push("(stopped)".into());
            }
        }
    }
}

/// What a test answers to a command line and its stdin.
#[cfg(test)]
type Answer = Box<dyn FnMut(&[String], &[u8]) -> Result<Output, Error> + Send>;

#[cfg(test)]
struct Fake {
    answer: Answer,
    ran: Vec<String>,
    /// A run whose command line contains this text takes so long; `began` is told when it started.
    slow: Option<(String, Duration, Arc<tokio::sync::Notify>)>,
}

impl Programs {
    /// The system's.
    pub fn system() -> Self {
        Self::default()
    }

    /// Run `argv` to its end (on the event loop); a program that takes longer is killed. A failing exit code is an
    /// error only with `Options::check`.
    pub async fn run(
        &self,
        argv: &[&str],
        limit: Duration,
        options: Options,
    ) -> Result<Output, Error> {
        #[cfg(test)]
        if let Some(fake) = &self.0 {
            let argv: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
            let slow = {
                let mut fake = fake.lock().unwrap();
                fake.ran.push(argv.join(" "));
                fake.slow
                    .clone()
                    .filter(|(part, ..)| argv.iter().any(|arg| arg.contains(part)))
            };
            if let Some((_, takes, began)) = slow {
                began.notify_one();
                tokio::time::sleep(takes.min(limit)).await;
                if takes > limit {
                    return Err(Error::new(dk::process::TIMED_OUT, "timed out"));
                }
            }
            let mut fake = fake.lock().unwrap();
            let output = (fake.answer)(&argv, options.input.as_deref().unwrap_or_default())?;
            return match options.check && output.returncode != 0 {
                true => Err(Error::new(dk::process::FAILED, "a program failed")),
                false => Ok(output),
            };
        }
        dk::process::run(argv, limit, options).await
    }

    /// Start `argv` (on the event loop), without its output, and leave it running. A test that answers a failing exit
    /// code has a program that ended at once.
    pub fn start(&self, argv: &[&str]) -> Result<Started, Error> {
        #[cfg(test)]
        if let Some(fake) = &self.0 {
            let argv: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
            let mut fake = fake.lock().unwrap();
            fake.ran.push(argv.join(" "));
            let output = (fake.answer)(&argv, &[])?;
            return Ok(Started::Fake(output.returncode != 0, self.clone()));
        }
        let mut command = tokio::process::Command::new(argv[0]);
        command
            .args(&argv[1..])
            .env_clear()
            .envs(dk::process::system_env(&[("LC_ALL", "C.UTF-8")]))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        dk::sys::die_with_plugin(&mut command);
        Ok(Started::Real(Box::new(command.spawn()?)))
    }
}

#[cfg(test)]
impl Programs {
    /// Every program is answered by `answer`, none runs.
    pub fn fake(
        mut answer: impl FnMut(&[String]) -> Result<Output, Error> + Send + 'static,
    ) -> Self {
        Self::fake_with_input(move |argv, _| answer(argv))
    }

    /// The same, for programs that read their stdin.
    pub fn fake_with_input(
        answer: impl FnMut(&[String], &[u8]) -> Result<Output, Error> + Send + 'static,
    ) -> Self {
        Self(Some(Arc::new(Mutex::new(Fake {
            answer: Box::new(answer),
            ran: vec![],
            slow: None,
        }))))
    }

    /// A run whose command line contains `part` never ends by itself; `began` is told when it started.
    pub fn hang(&self, part: &str, began: Arc<tokio::sync::Notify>) {
        self.slow(part, Duration::MAX, began);
    }

    /// The same, but it ends after `takes`.
    pub fn slow(&self, part: &str, takes: Duration, began: Arc<tokio::sync::Notify>) {
        let fake = self.0.as_ref().expect("a fake");
        fake.lock().unwrap().slow = Some((part.to_owned(), takes, began));
    }

    /// The command lines since the last call.
    pub fn ran(&self) -> Vec<String> {
        let fake = self.0.as_ref().expect("a fake");
        std::mem::take(&mut fake.lock().unwrap().ran)
    }
}

/// The output of a program that ended with `code`, for tests.
#[cfg(test)]
pub fn ended(code: i32, stdout: &str) -> Result<Output, Error> {
    Ok(Output {
        returncode: code,
        stdout: stdout.into(),
        stderr: vec![],
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::core::testing::{Scratch, in_use};

    #[test]
    fn a_started_program_runs_until_its_stop_and_one_that_ended_says_so() {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        runtime.enable_all().build().unwrap().block_on(async {
            let root = Scratch::new();
            let pipe = root.0.join("pipe");
            nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).unwrap();
            let programs = Programs::system();
            // nobody writes to the pipe, so it would read forever
            let mut reads = programs.start(&["cat", pipe.to_str().unwrap()]).unwrap();
            assert!(!reads.ended());
            reads.stop().await;
            assert!(!in_use(&pipe));
            let mut short = programs.start(&["true"]).unwrap();
            while !short.ended() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(programs.start(&["no such program"]).is_err());
        });
    }
}
