// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Other programs, with a time limit and the system's libraries (`dk::process::run`). A test answers in their place.

use std::time::Duration;

use dk::Error;
use dk::process::{Options, Output};

#[cfg(test)]
use std::sync::{Arc, Mutex};

/// Runs programs; clones are the same.
#[derive(Clone, Default)]
pub struct Programs(#[cfg(test)] Option<Arc<Mutex<Fake>>>);

/// What a test answers to a command line and its stdin.
#[cfg(test)]
type Answer = Box<dyn FnMut(&[String], &[u8]) -> Result<Output, Error> + Send>;

#[cfg(test)]
struct Fake {
    answer: Answer,
    ran: Vec<String>,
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
            let mut fake = fake.lock().unwrap();
            fake.ran.push(argv.join(" "));
            let output = (fake.answer)(&argv, options.input.as_deref().unwrap_or_default())?;
            return match options.check && output.returncode != 0 {
                true => Err(Error::new("CalledProcessError", "a program failed")),
                false => Ok(output),
            };
        }
        dk::process::run(argv, limit, options).await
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
        }))))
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
