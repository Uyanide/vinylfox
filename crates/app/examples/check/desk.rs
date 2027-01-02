//! The conversation with the person at the machine, and the results.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use anyhow::Result;

/// How often a step looks for what it waits for.
const POLL: Duration = Duration::from_millis(50);

pub enum Verdict {
    Passed,
    Failed(String),
}

enum Outcome {
    Passed,
    Skipped,
    Failed(String),
}

pub struct Desk {
    /// Has one line read: the player needs the terminal for itself in between.
    wanted: Sender<()>,
    lines: Receiver<String>,
    /// Whether a line was wanted that did not come yet.
    reading: bool,
    results: Vec<(String, Outcome)>,
}

impl Desk {
    pub fn new() -> Self {
        let (tx, lines) = mpsc::channel();
        let (wanted, want) = mpsc::channel();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lines();
            while want.recv().is_ok() {
                let Some(Ok(line)) = stdin.next() else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self { wanted, lines, reading: false, results: Vec::new() }
    }

    fn line(&mut self, wait: Option<Duration>) -> std::result::Result<String, RecvTimeoutError> {
        if !self.reading {
            let _ = self.wanted.send(());
            self.reading = true;
        }
        let line = match wait {
            Some(wait) => self.lines.recv_timeout(wait),
            None => self.lines.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        self.reading = line.is_err();
        line
    }

    /// Has the person do one thing in the player, which `open` gives this terminal, and answer
    /// `question` about it. That is told ahead, so there is nothing to remember. Returns what
    /// `open` did and whether the answer was yes, `None` if skipped.
    ///
    /// Not after an `act`, which may leave a line wanted: the player would not get it.
    pub fn look<T>(
        &mut self,
        name: &str,
        todo: &str,
        question: &str,
        open: impl FnOnce() -> Result<T>,
    ) -> Result<Option<(T, bool)>> {
        println!("\n> {todo} Then quit with q.\n  Watch for: {question}");
        println!("  (Enter: open the player, s: skip)");
        debug_assert!(!self.reading, "a look after an act");
        if !matches!(self.line(None), Ok(line) if line.trim() != "s") {
            self.record(name, Outcome::Skipped);
            return Ok(None);
        }
        let opened = open()?;
        Ok(Some((opened, self.ask(name, question))))
    }

    /// Asks for `action` and waits until `judge` reaches a verdict. Returns whether it passed.
    pub fn act(
        &mut self,
        name: &str,
        action: &str,
        mut judge: impl FnMut() -> Option<Verdict>,
    ) -> bool {
        println!("\n> {action}\n  (waiting; s: skip, f: nothing happens)");
        self.forget_typed();
        let outcome = loop {
            match judge() {
                Some(Verdict::Passed) => break Outcome::Passed,
                Some(Verdict::Failed(why)) => break Outcome::Failed(why),
                None => {}
            }
            match self.line(Some(POLL)) {
                Ok(line) if line.trim() == "s" => break Outcome::Skipped,
                Ok(line) if line.trim() == "f" => break Outcome::Failed("nothing seen".into()),
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Outcome::Skipped,
            }
        };
        self.record(name, outcome)
    }

    /// Asks what only a person can see. Returns whether the answer was yes.
    pub fn ask(&mut self, name: &str, question: &str) -> bool {
        println!("\n? {question}\n  (y / n, optionally with a remark; s: skip)");
        self.forget_typed();
        let outcome = loop {
            let Ok(line) = self.line(None) else { break Outcome::Skipped };
            let (answer, remark) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
            match answer {
                "y" => break Outcome::Passed,
                "n" => break Outcome::Failed(format!("seen to be wrong {remark}")),
                "s" => break Outcome::Skipped,
                _ => println!("  y, n or s"),
            }
        };
        self.record(name, outcome)
    }

    /// Records what needed nobody. Returns whether it passed.
    pub fn verify(&mut self, name: &str, verdict: Verdict) -> bool {
        let outcome = match verdict {
            Verdict::Passed => Outcome::Passed,
            Verdict::Failed(why) => Outcome::Failed(why),
        };
        self.record(name, outcome)
    }

    /// Notes a step that has nothing to check here.
    pub fn pass_over(&mut self, name: &str, why: &str) {
        self.record(&format!("{name} ({why})"), Outcome::Skipped);
    }

    pub fn fail(&mut self, name: &str, why: &str) {
        self.record(name, Outcome::Failed(why.into()));
    }

    /// An answer typed ahead belongs to an earlier step.
    fn forget_typed(&mut self) {
        while self.lines.try_recv().is_ok() {
            self.reading = false;
        }
    }

    fn record(&mut self, name: &str, outcome: Outcome) -> bool {
        println!("  {}: {name}", outcome.word());
        if let Outcome::Failed(why) = &outcome {
            println!("  {why}");
        }
        let passed = matches!(outcome, Outcome::Passed);
        self.results.push((name.into(), outcome));
        passed
    }

    /// Prints the results to hand in. Returns whether nothing failed.
    pub fn report(&self) -> bool {
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let build = if cfg!(debug_assertions) { "debug" } else { "release" };
        println!("\n{} on {os} {arch}, {build}", env!("CARGO_PKG_VERSION"));
        for (name, outcome) in &self.results {
            match outcome {
                Outcome::Failed(why) => println!("{:7} {name}: {why}", outcome.word()),
                _ => println!("{:7} {name}", outcome.word()),
            }
        }
        !self.results.iter().any(|(_, outcome)| matches!(outcome, Outcome::Failed(_)))
    }
}

impl Outcome {
    fn word(&self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Skipped => "skipped",
            Self::Failed(_) => "FAILED",
        }
    }
}
