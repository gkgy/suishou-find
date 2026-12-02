use std::{
    collections::HashSet,
    io::ErrorKind,
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use serde::{Deserialize, Serialize};

const ENDPOINT: &str = "http://127.0.0.1:8020";
const DEBOUNCE: Duration = Duration::from_millis(300);
const SHORT_TIMEOUT: Duration = Duration::from_secs(5);
const AI_TIMEOUT: Duration = Duration::from_secs(110);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Fast,
    Hybrid,
}

impl Mode {
    fn parameter(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Hybrid => "hybrid",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Offline,
    Timeout,
    Http(u16),
    InvalidResponse,
    NoEligibleFiles,
    RequestFailed,
}

impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Timeout(_) => Self::Timeout,
            ureq::Error::StatusCode(code) => Self::Http(code),
            ureq::Error::Json(error) if error.io_error_kind() == Some(ErrorKind::TimedOut) => {
                Self::Timeout
            }
            ureq::Error::Json(_) => Self::InvalidResponse,
            ureq::Error::ConnectionFailed | ureq::Error::HostNotFound => Self::Offline,
            ureq::Error::Io(error) => match error.kind() {
                ErrorKind::TimedOut => Self::Timeout,
                ErrorKind::ConnectionRefused => Self::Offline,
                ErrorKind::InvalidData => Self::InvalidResponse,
                _ => Self::RequestFailed,
            },
            _ => Self::RequestFailed,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Hit {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(alias = "path")]
    pub abs_path: String,
    #[serde(default)]
    pub snippet: Option<String>,
}

impl Hit {
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|name| !name.is_empty())
            .or_else(|| Path::new(&self.abs_path).file_name()?.to_str())
            .unwrap_or(&self.abs_path)
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Source {
    Path(String),
    File(Hit),
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(alias = "hits")]
    matches: Vec<Hit>,
    answer: Option<String>,
    sources: Option<Vec<Source>>,
}

#[derive(Debug)]
pub struct Results {
    pub files: Vec<Hit>,
    pub answer: Option<String>,
}

impl SearchResponse {
    fn into_results(self, mode: Mode) -> Results {
        let mut files = match mode {
            Mode::Fast => self.matches,
            Mode::Hybrid => self
                .sources
                .unwrap_or_default()
                .into_iter()
                .map(|source| match source {
                    Source::Path(abs_path) => self
                        .matches
                        .iter()
                        .find(|hit| hit.abs_path == abs_path)
                        .cloned()
                        .unwrap_or(Hit {
                            name: None,
                            abs_path,
                            snippet: None,
                        }),
                    Source::File(hit) => hit,
                })
                .collect(),
        };
        let mut seen = HashSet::new();
        files.retain(|hit| {
            Path::new(&hit.abs_path).is_absolute() && seen.insert(hit.abs_path.clone())
        });
        Results {
            files,
            answer: self.answer,
        }
    }
}

#[derive(Serialize)]
struct ScanRequest<'a> {
    paths: [&'a str; 1],
    async_mode: bool,
}

#[derive(Deserialize)]
struct ScanResponse {
    queued: usize,
}

#[derive(Clone)]
pub struct Client {
    endpoint: String,
    short_timeout: Duration,
    ai_timeout: Duration,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            endpoint: ENDPOINT.into(),
            short_timeout: SHORT_TIMEOUT,
            ai_timeout: AI_TIMEOUT,
        }
    }
}

impl Client {
    fn agent(&self, timeout: Duration) -> ureq::Agent {
        ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(self.short_timeout))
            .timeout_global(Some(timeout))
            .build()
            .into()
    }

    fn search(&self, mode: Mode, query: &str) -> Result<Results, Error> {
        let timeout = match mode {
            Mode::Fast => self.short_timeout,
            Mode::Hybrid => self.ai_timeout,
        };
        let response: SearchResponse = self
            .agent(timeout)
            .get(format!("{}/api/search", self.endpoint))
            .query("q", query)
            .query("mode", mode.parameter())
            .query("limit", "30")
            .call()?
            .body_mut()
            .read_json()?;
        Ok(response.into_results(mode))
    }

    pub fn scan(&self, path: &str) -> Result<(), Error> {
        let response: ScanResponse = self
            .agent(self.short_timeout)
            .post(format!("{}/api/scan", self.endpoint))
            .send_json(ScanRequest {
                paths: [path],
                async_mode: true,
            })?
            .body_mut()
            .read_json()?;
        if response.queued == 0 {
            return Err(Error::NoEligibleFiles);
        }
        Ok(())
    }
}

pub fn background<T: Send + 'static>(
    context: &egui::Context,
    request: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<Receiver<Result<T, Error>>, Error> {
    let (sender, receiver) = mpsc::channel();
    let context = context.clone();
    thread::Builder::new()
        .name("asset-hub".into())
        .spawn(move || {
            let _ = sender.send(request());
            context.request_repaint();
        })
        .map_err(|_| Error::RequestFailed)?;
    Ok(receiver)
}

pub fn poll<T>(receiver: &Receiver<Result<T, Error>>) -> Option<Result<T, Error>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Disconnected) => Some(Err(Error::RequestFailed)),
        Err(TryRecvError::Empty) => None,
    }
}

struct InFlight {
    sequence: u64,
    receiver: Receiver<Result<Results, Error>>,
}

#[derive(Default)]
pub struct Search {
    mode: Option<Mode>,
    query: String,
    sequence: u64,
    due: Option<Instant>,
    fast: Option<InFlight>,
    hybrid: Option<InFlight>,
    pub result: Option<Result<Results, Error>>,
}

impl Search {
    pub fn set_input(&mut self, mode: Option<Mode>, query: &str, now: Instant) {
        let query = if mode.is_some() { query.trim() } else { "" };
        if self.mode != mode || self.query != query {
            self.mode = mode;
            self.query = query.to_owned();
            self.sequence += 1;
            self.result = None;
            self.due = (mode == Some(Mode::Fast) && !query.is_empty()).then_some(now + DEBOUNCE);
        }
    }

    pub fn submit(&mut self, now: Instant) {
        let can_retry = self.result.as_ref().is_some_and(Result::is_err);
        if (self.mode == Some(Mode::Hybrid) || can_retry)
            && !self.query.is_empty()
            && !self.loading()
        {
            self.sequence += 1;
            self.result = None;
            self.due = Some(now);
        }
    }

    pub fn loading(&self) -> bool {
        self.due.is_some()
            || [&self.fast, &self.hybrid]
                .into_iter()
                .flatten()
                .any(|request| request.sequence == self.sequence)
    }

    pub fn tick(&mut self, client: &Client, context: &egui::Context, now: Instant) {
        for slot in [&mut self.fast, &mut self.hybrid] {
            if let Some(request) = slot
                && let Some(result) = poll(&request.receiver)
            {
                if request.sequence == self.sequence {
                    self.result = Some(result);
                }
                *slot = None;
            }
        }
        let (Some(mode), Some(due)) = (self.mode, self.due) else {
            return;
        };
        if now < due {
            context.request_repaint_after(due - now);
            return;
        }
        let slot = match mode {
            Mode::Fast => &mut self.fast,
            Mode::Hybrid => &mut self.hybrid,
        };
        // Coalesce edits while a request in the same mode is still running.
        if slot.is_some() {
            return;
        }
        let client = client.clone();
        let query = self.query.clone();
        self.due = None;
        match background(context, move || client.search(mode, &query)) {
            Ok(receiver) => {
                *slot = Some(InFlight {
                    sequence: self.sequence,
                    receiver,
                })
            }
            Err(error) => self.result = Some(Err(error)),
        }
    }
}

#[cfg(test)]
mod tests;
