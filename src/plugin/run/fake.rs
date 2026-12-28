//! A runner that starts nothing: it keeps what it was asked and answers what
//! the test put there.

use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use super::{Command, Runner};
use crate::preview_hook::{Captured, Failed, RunError};

#[derive(Default)]
pub struct Fake {
    pub ran: Mutex<Vec<Command>>,
    /// Answered in turn; the last one stays.
    pub answers: Mutex<Vec<Result<String, String>>>,
}

impl Fake {
    pub fn answering(text: &str) -> std::sync::Arc<Fake> {
        let fake = Fake::default();
        fake.say(Ok(text));
        std::sync::Arc::new(fake)
    }

    /// The next answer: output, or the first line of stderr of a failure.
    pub fn say(&self, answer: Result<&str, &str>) {
        let mut all = self.answers.lock().unwrap();
        all.clear();
        all.push(answer.map(String::from).map_err(String::from));
    }

    pub fn count(&self) -> usize {
        self.ran.lock().unwrap().len()
    }

    pub fn last(&self) -> Command {
        self.ran
            .lock()
            .unwrap()
            .last()
            .expect("nothing ran")
            .clone()
    }
}

impl Runner for Fake {
    fn run(&self, command: &Command, _: &AtomicBool) -> Result<Captured, Failed> {
        self.ran.lock().unwrap().push(command.clone());
        match self.answers.lock().unwrap().first() {
            Some(Ok(text)) => Ok(Captured {
                bytes: text.clone().into_bytes(),
                truncated: false,
            }),
            Some(Err(line)) => Err(Failed {
                error: RunError::Exit(Some(1)),
                stderr: Some(line.clone()),
            }),
            None => Ok(Captured {
                bytes: Vec::new(),
                truncated: false,
            }),
        }
    }
}
