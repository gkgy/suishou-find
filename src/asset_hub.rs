use std::{
    collections::{HashSet, VecDeque},
    io::ErrorKind,
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use serde::{Deserialize, Serialize};

const ENDPOINT: &str = "http://127.0.0.1:8020";
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(120);
const SHORT_TIMEOUT: Duration = Duration::from_secs(5);
const AI_TIMEOUT: Duration = Duration::from_secs(110);
pub(crate) const CACHE_CAPACITY: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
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

/// Collapse `\r`, `\n`, tabs and repeated spaces into single spaces for one-line table cells.
pub fn compact_snippet(snippet: &str) -> String {
    snippet.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Source {
    Path(String),
    File(Hit),
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default, alias = "hits")]
    matches: Vec<Hit>,
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    sources: Option<Vec<Source>>,
    #[serde(default)]
    degraded: bool,
    #[serde(default)]
    graph_status: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Results {
    pub files: Vec<Hit>,
    pub answer: Option<String>,
    pub degraded: bool,
    pub graph_status: Option<String>,
}

impl SearchResponse {
    fn into_results(self, mode: Mode) -> Results {
        let degraded = self.degraded
            || self
                .graph_status
                .as_deref()
                .is_some_and(|status| status.to_ascii_lowercase().contains("degraded"));
        let mut files = match mode {
            Mode::Fast => self.matches,
            Mode::Hybrid => {
                let mut cited: Vec<Hit> = self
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
                        Source::File(mut hit) => {
                            if (hit.snippet.is_none()
                                || hit.name.as_deref().is_none_or(str::is_empty))
                                && let Some(matched) = self
                                    .matches
                                    .iter()
                                    .find(|candidate| candidate.abs_path == hit.abs_path)
                            {
                                if hit.name.as_deref().is_none_or(str::is_empty) {
                                    hit.name = matched.name.clone();
                                }
                                if hit.snippet.is_none() {
                                    hit.snippet = matched.snippet.clone();
                                }
                            }
                            hit
                        }
                    })
                    .collect();
                if degraded {
                    cited.extend(self.matches);
                }
                cited
            }
        };
        let mut seen = HashSet::new();
        files.retain(|hit| {
            Path::new(&hit.abs_path).is_absolute() && seen.insert(hit.abs_path.clone())
        });
        Results {
            files,
            answer: self.answer,
            degraded,
            graph_status: self.graph_status,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct TarmacStatus {
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub yielding: bool,
    #[serde(default)]
    pub active_requests: usize,
    #[serde(default)]
    pub pressure_level: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct IdleScanStatus {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub status_label: Option<String>,
    #[serde(default)]
    pub pending_estimate: usize,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Health {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub assets: usize,
    #[serde(default)]
    pub queued: usize,
    #[serde(default)]
    pub active: usize,
    #[serde(default)]
    pub tarmac: Option<TarmacStatus>,
    #[serde(default)]
    pub idle_scan: Option<IdleScanStatus>,
}

impl Health {
    pub fn ai_busy(&self) -> bool {
        self.tarmac.as_ref().is_some_and(|tarmac| {
            tarmac.yielding
                || (!tarmac.pressure_level.is_empty()
                    && !tarmac.pressure_level.eq_ignore_ascii_case("normal")
                    && !tarmac.pressure_level.eq_ignore_ascii_case("low"))
        })
    }

    pub fn ai_disconnected(&self) -> bool {
        self.tarmac.as_ref().is_some_and(|tarmac| !tarmac.connected)
    }

    pub fn background_scanning(&self) -> bool {
        self.idle_scan.as_ref().is_some_and(|scan| scan.running)
    }

    pub fn scan_busy(&self) -> bool {
        self.queued > 0 || self.active > 0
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
    agent: ureq::Agent,
}

impl Default for Client {
    fn default() -> Self {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(SHORT_TIMEOUT))
            .build()
            .into();
        Self {
            endpoint: ENDPOINT.into(),
            short_timeout: SHORT_TIMEOUT,
            ai_timeout: AI_TIMEOUT,
            agent,
        }
    }
}

impl Client {
    #[cfg(test)]
    pub(crate) fn with_endpoint(endpoint: String) -> Self {
        Self {
            endpoint,
            ..Self::default()
        }
    }

    fn read_json<T: for<'de> Deserialize<'de>>(
        mut response: ureq::http::Response<ureq::Body>,
    ) -> Result<T, Error> {
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(Error::Http(status));
        }
        Ok(response.body_mut().read_json()?)
    }

    pub fn search(&self, mode: Mode, query: &str) -> Result<Results, Error> {
        let timeout = match mode {
            Mode::Fast => self.short_timeout,
            Mode::Hybrid => self.ai_timeout,
        };
        let response = self
            .agent
            .get(format!("{}/api/search", self.endpoint))
            .config()
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(self.short_timeout))
            .timeout_global(Some(timeout))
            .build()
            .query("q", query)
            .query("mode", mode.parameter())
            .query("limit", "30")
            .call()?;
        let parsed: SearchResponse = Self::read_json(response)?;
        Ok(parsed.into_results(mode))
    }

    pub fn scan(&self, path: &str) -> Result<usize, Error> {
        let response = self
            .agent
            .post(format!("{}/api/scan", self.endpoint))
            .config()
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(self.short_timeout))
            .timeout_global(Some(self.short_timeout))
            .build()
            .send_json(ScanRequest {
                paths: [path],
                async_mode: true,
            })?;
        let parsed: ScanResponse = Self::read_json(response)?;
        if parsed.queued == 0 {
            return Err(Error::NoEligibleFiles);
        }
        Ok(parsed.queued)
    }

    pub fn health(&self) -> Result<Health, Error> {
        let response = self
            .agent
            .get(format!("{}/health", self.endpoint))
            .config()
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(self.short_timeout))
            .timeout_global(Some(self.short_timeout))
            .build()
            .call()?;
        Self::read_json(response)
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
    query: String,
    started_at: Instant,
    receiver: Receiver<Result<Results, Error>>,
}

#[derive(Default)]
struct ModeSlot {
    query: String,
    sequence: u64,
    due: Option<Instant>,
    cancelled: bool,
    in_flight: Option<InFlight>,
    result: Option<Result<Results, Error>>,
    result_query: Option<String>,
}

impl ModeSlot {
    fn loading(&self) -> bool {
        self.due.is_some()
            || self
                .in_flight
                .as_ref()
                .is_some_and(|request| request.sequence == self.sequence)
    }

    fn elapsed(&self, now: Instant) -> Option<Duration> {
        self.in_flight
            .as_ref()
            .filter(|request| request.sequence == self.sequence)
            .map(|request| now.saturating_duration_since(request.started_at))
            .or_else(|| self.due.map(|_| Duration::ZERO))
    }
}

#[derive(Default)]
pub struct Search {
    mode: Option<Mode>,
    fast: ModeSlot,
    hybrid: ModeSlot,
    cache: VecDeque<((Mode, String), Results)>,
}

impl Search {
    fn slot(&self, mode: Mode) -> &ModeSlot {
        match mode {
            Mode::Fast => &self.fast,
            Mode::Hybrid => &self.hybrid,
        }
    }

    fn slot_mut(&mut self, mode: Mode) -> &mut ModeSlot {
        match mode {
            Mode::Fast => &mut self.fast,
            Mode::Hybrid => &mut self.hybrid,
        }
    }

    fn cache_get(&mut self, mode: Mode, query: &str) -> Option<Results> {
        let position = self
            .cache
            .iter()
            .position(|((cached_mode, cached_query), _)| {
                *cached_mode == mode && cached_query == query
            })?;
        let entry = self.cache.remove(position)?;
        let value = entry.1.clone();
        self.cache.push_front(entry);
        Some(value)
    }

    fn cache_insert(&mut self, mode: Mode, query: String, results: Results) {
        if results.degraded {
            return;
        }
        if let Some(position) = self
            .cache
            .iter()
            .position(|((cached_mode, cached_query), _)| {
                *cached_mode == mode && cached_query == &query
            })
        {
            self.cache.remove(position);
        }
        if self.cache.len() >= CACHE_CAPACITY {
            self.cache.pop_back();
        }
        self.cache.push_front(((mode, query), results));
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    pub fn result(&self, mode: Mode) -> Option<&Result<Results, Error>> {
        self.slot(mode).result.as_ref()
    }

    pub fn result_query(&self, mode: Mode) -> Option<&str> {
        self.slot(mode).result_query.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn set_result_for_test(&mut self, mode: Mode, result: Result<Results, Error>) {
        let slot = self.slot_mut(mode);
        slot.result = Some(result);
    }

    pub fn set_input(&mut self, mode: Option<Mode>, query: &str, now: Instant) {
        self.mode = mode;
        let Some(mode) = mode else {
            return;
        };
        let trimmed = query.trim();
        match mode {
            Mode::Fast => {
                if self.fast.query != trimmed {
                    self.fast.query = trimmed.to_owned();
                    self.fast.cancelled = false;
                    self.fast.sequence += 1;
                    if trimmed.is_empty() {
                        self.fast.due = None;
                        self.fast.result = None;
                        self.fast.result_query = None;
                    } else if let Some(cached) = self.cache_get(Mode::Fast, trimmed) {
                        self.fast.due = None;
                        self.fast.result = Some(Ok(cached));
                        self.fast.result_query = Some(trimmed.to_owned());
                    } else {
                        self.fast.result = None;
                        self.fast.result_query = None;
                        self.fast.due = Some(now + DEBOUNCE);
                    }
                } else if !self.fast.cancelled
                    && !trimmed.is_empty()
                    && self.fast.result.is_none()
                    && !self.fast.loading()
                {
                    if let Some(cached) = self.cache_get(Mode::Fast, trimmed) {
                        self.fast.result = Some(Ok(cached));
                        self.fast.result_query = Some(trimmed.to_owned());
                    } else {
                        self.fast.due = Some(now + DEBOUNCE);
                    }
                }
            }
            Mode::Hybrid => {
                // Keep existing AI answer & citations while editing input or switching tabs.
                if self.hybrid.query != trimmed {
                    self.hybrid.query = trimmed.to_owned();
                }
            }
        }
    }

    /// Submit the active query for `mode`.
    /// - When `bypass_cache` is false, checks the bounded memory cache first (0ms hit).
    /// - When `bypass_cache` is true (Enter in Fast, Retry, Regenerate, or re-asking the same question),
    ///   bypasses cache and immediately dispatches a fresh request.
    /// Returns `true` if a request was scheduled or satisfied from cache.
    pub fn submit_mode(&mut self, mode: Mode, now: Instant, bypass_cache: bool) -> bool {
        let query = self.slot(mode).query.clone();
        if query.is_empty() {
            return false;
        }
        match mode {
            Mode::Fast => {
                if !bypass_cache
                    && let Some(cached) = self.cache_get(Mode::Fast, &query)
                {
                    self.fast.in_flight = None;
                    self.fast.cancelled = false;
                    self.fast.sequence += 1;
                    self.fast.due = None;
                    self.fast.result = Some(Ok(cached));
                    self.fast.result_query = Some(query);
                    return true;
                }
                self.fast.in_flight = None;
                self.fast.cancelled = false;
                self.fast.sequence += 1;
                self.fast.result = None;
                self.fast.result_query = None;
                self.fast.due = Some(now);
                true
            }
            Mode::Hybrid => {
                if self.hybrid.loading() && !bypass_cache {
                    return false;
                }
                let same_completed_query = self.hybrid.result_query.as_deref()
                    == Some(query.as_str())
                    && self.hybrid.result.as_ref().is_some_and(Result::is_ok);
                let should_bypass = bypass_cache || same_completed_query;
                if !should_bypass
                    && let Some(cached) = self.cache_get(Mode::Hybrid, &query)
                {
                    self.hybrid.in_flight = None;
                    self.hybrid.cancelled = false;
                    self.hybrid.sequence += 1;
                    self.hybrid.due = None;
                    self.hybrid.result = Some(Ok(cached));
                    self.hybrid.result_query = Some(query);
                    return true;
                }
                // Clear any existing in-flight request before bumping sequence so bypass_cache
                // submissions are never blocked by the old slot.
                self.hybrid.in_flight = None;
                self.hybrid.cancelled = false;
                self.hybrid.sequence += 1;
                if self.hybrid.result.as_ref().is_some_and(Result::is_err) {
                    self.hybrid.result = None;
                    self.hybrid.result_query = None;
                }
                self.hybrid.due = Some(now);
                true
            }
        }
    }

    pub fn cancel(&mut self, mode: Mode) -> bool {
        let slot = self.slot_mut(mode);
        if !slot.loading() {
            return false;
        }
        slot.sequence += 1;
        slot.due = None;
        slot.in_flight = None;
        slot.cancelled = true;
        true
    }

    pub fn loading(&self, mode: Mode) -> bool {
        self.slot(mode).loading()
    }

    pub fn elapsed(&self, mode: Mode, now: Instant) -> Option<Duration> {
        self.slot(mode).elapsed(now)
    }

    pub fn tick(&mut self, client: &Client, context: &egui::Context, now: Instant) {
        let mut completed = Vec::new();
        for mode in [Mode::Fast, Mode::Hybrid] {
            let slot = self.slot_mut(mode);
            if let Some(request) = &slot.in_flight
                && let Some(result) = poll(&request.receiver)
            {
                let finished = slot.in_flight.take().expect("checked in_flight");
                if finished.sequence == slot.sequence {
                    if let Ok(ref ok) = result {
                        completed.push((mode, finished.query.clone(), ok.clone()));
                    }
                    slot.result = Some(result);
                    slot.result_query = Some(finished.query);
                }
            }
        }
        for (mode, query, results) in completed {
            self.cache_insert(mode, query, results);
        }

        for mode in [Mode::Fast, Mode::Hybrid] {
            let slot = self.slot_mut(mode);
            let Some(due) = slot.due else {
                continue;
            };
            if now < due {
                context.request_repaint_after(due - now);
                continue;
            }
            // Coalesce edits while a request in the same mode is still running.
            if slot.in_flight.is_some() {
                continue;
            }
            let client = client.clone();
            let query = slot.query.clone();
            let sequence = slot.sequence;
            slot.due = None;
            let request_query = query.clone();
            match background(context, move || client.search(mode, &request_query)) {
                Ok(receiver) => {
                    slot.in_flight = Some(InFlight {
                        sequence,
                        query,
                        started_at: now,
                        receiver,
                    });
                }
                Err(error) => {
                    slot.result = Some(Err(error));
                    slot.result_query = Some(query);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
