//! What an image build or download is doing, in plain words, from docker's real output.
//!
//! Provisioning runs `docker compose --progress plain build <service>`: compose prints one
//! line of its own (" Image <name> Building") and then BuildKit's plain progress, the same
//! format as `docker build --progress=plain` (`util/progress/progressui/printer.go`):
//!
//! - `#N [stage i/n] <instruction>` when a Dockerfile step starts (stage empty for a
//!   single-stage file), `#N DONE 1.2s` / `#N CACHED` when it ends;
//! - `#N <seconds> <text>` for each line the step's command prints (apt, pip, our scripts);
//! - `#N <id> <current> / <total> <seconds>s[ done]` for a transfer status (an image layer
//!   being downloaded is `sha256:<digest>`; unpacking it is `extracting sha256:<digest>`),
//!   sizes in decimal units (`1.05GB`);
//! - `#N exporting to image` ... for writing the result.
//!
//! The raw lines go to the setup log unchanged. From them this module makes what the user
//! sees: one plain description per Dockerfile step, with the real numbers the output has
//! (bytes, package and file counts) and nothing raw (no hashes, ids, tool or model names).
//! It also keeps a progress fraction weighted by the kind of each step, which never goes
//! back, also when a total (the base image's size) grows while layers are announced.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

/// What is being prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    Watcher,
    Translator,
    Reader,
    /// FlareSolverr, which the reader uses for some sites.
    Helper,
}

impl Subject {
    pub fn label(self) -> &'static str {
        match self {
            Subject::Watcher => "Preparing the watcher",
            Subject::Translator => "Preparing the translator",
            Subject::Reader => "Downloading the reader",
            Subject::Helper => "Downloading the reader's page helper",
        }
    }
    /// The image a build starts from, or the image a download is.
    fn base(self) -> &'static str {
        match self {
            Subject::Watcher => "the watcher's base",
            Subject::Translator => "the translation engine's base",
            Subject::Reader => "the reader",
            Subject::Helper => "the reader's page helper",
        }
    }
    fn saving(self) -> &'static str {
        match self {
            Subject::Watcher => "Saving the watcher",
            _ => "Saving the translator",
        }
    }
}

// ---------------------------------------------------------------- sizes

/// Decimal (docker, apt, pip: 1 kB = 1000 B) or binary (tqdm with 1024 steps).
#[derive(Debug, Clone, Copy)]
pub enum Units {
    Decimal,
    Binary,
}

/// `1.05GB`, `285 MB` (spaces removed by the caller or not), `1184kB`, `1.51G`, `622M`.
pub fn parse_size(s: &str, units: Units) -> Option<u64> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    let step: f64 = match units {
        Units::Decimal => 1000.0,
        Units::Binary => 1024.0,
    };
    let unit = unit.trim_end_matches("iB").trim_end_matches('B');
    let mult = match unit {
        "" => 1.0,
        "k" | "K" => step,
        "M" => step.powi(2),
        "G" => step.powi(3),
        "T" => step.powi(4),
        _ => return None,
    };
    Some((n * mult) as u64)
}

/// Sizes as the user reads them: `2.1 GB`, `581 MB`, `350 kB` (decimal, like Docker).
pub fn fmt_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} kB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ---------------------------------------------------------------- steps

/// What a Dockerfile step does, from its instruction (the Dockerfile and the step header
/// carry the same text, with build arguments filled in in the header).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Base,
    SystemPackages,
    Source,
    UnpackSource,
    Software,
    GpuLibrary,
    OptionalFiles,
    TranslationFiles,
    Check,
    Fixes,
    Copy,
    Cleanup,
    WatcherPackages,
    Export,
    Other,
}

pub fn kind_of(instruction: &str) -> Kind {
    let i = instruction.trim();
    let upper = i
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let has = |s: &str| i.contains(s);
    match upper.as_str() {
        "FROM" => Kind::Base,
        "ADD" => Kind::Source,
        "COPY" | "WORKDIR" => Kind::Copy,
        "RUN" if has("apt-get") && has("install") && !has("pip install") => Kind::SystemPackages,
        "RUN" if has("tar -xzf") => Kind::UnpackSource,
        "RUN" if has("python -m venv") || has("requirements-pinned") => Kind::Software,
        "RUN" if has("pip install") => Kind::GpuLibrary,
        "RUN" if has("docker_prepare.py") => Kind::OptionalFiles,
        "RUN" if has("verify_models.py") => Kind::TranslationFiles,
        "RUN" if has("git apply") => Kind::Fixes,
        "RUN" if has("check_runtime.py") => Kind::Check,
        "RUN" if has("rm -rf /tmp") => Kind::Cleanup,
        "RUN" if has("bun install") => Kind::WatcherPackages,
        _ => Kind::Other,
    }
}

/// Weight of a step in the bar: roughly its share of the time in the real builds of
/// this Dockerfile (apt 9 to 30 min, pip about 10 min, translation files 40 to 70 min,
/// saving 1 min); the base image's download is the largest single download.
fn weight(kind: Kind) -> u64 {
    match kind {
        Kind::Base => 250,
        Kind::SystemPackages => 150,
        Kind::Software => 150,
        Kind::TranslationFiles => 200,
        Kind::OptionalFiles => 60,
        Kind::WatcherPackages => 100,
        Kind::GpuLibrary => 40,
        Kind::Export => 50,
        Kind::Copy | Kind::Cleanup => 3,
        Kind::Source | Kind::UnpackSource | Kind::Check | Kind::Fixes | Kind::Other => 10,
    }
}

fn describe(kind: Kind, subject: Subject, step: (u64, u64)) -> String {
    match kind {
        // Whether it has to be downloaded shows only when the download starts.
        Kind::Base => format!("Checking {}", subject.base()),
        Kind::SystemPackages => "Installing system packages".into(),
        Kind::Source => "Downloading the translator's source".into(),
        Kind::UnpackSource => "Unpacking the translator's source".into(),
        Kind::Software => "Installing translation software".into(),
        Kind::GpuLibrary => "Installing a graphics library for the translator".into(),
        Kind::OptionalFiles => "Downloading optional translation files".into(),
        Kind::TranslationFiles => "Downloading translation files".into(),
        Kind::Check => "Checking the installed software".into(),
        Kind::Fixes => "Applying Biboo's fixes".into(),
        Kind::Copy => "Copying Biboo's files".into(),
        Kind::Cleanup => "Cleaning up".into(),
        Kind::WatcherPackages => "Installing the watcher's packages".into(),
        Kind::Export => subject.saving().into(),
        Kind::Other => format!("{}: step {} of {}", subject.label(), step.0, step.1),
    }
}

/// The steps BuildKit shows for a Dockerfile, in order: `FROM <image>`, `RUN`, `COPY`,
/// `ADD` and `WORKDIR` are steps; `FROM <earlier stage>` and other instructions are not.
pub fn dockerfile_steps(text: &str) -> Vec<Kind> {
    let mut instructions = Vec::new();
    let mut current = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('#') || (line.is_empty() && current.is_empty()) {
            continue;
        }
        match line.strip_suffix('\\') {
            Some(part) => {
                current.push_str(part);
                current.push(' ');
            }
            None => {
                current.push_str(line);
                instructions.push(std::mem::take(&mut current));
            }
        }
    }
    let mut stages: Vec<String> = Vec::new();
    let mut steps = Vec::new();
    for ins in instructions {
        let mut words = ins.split_whitespace();
        let keyword = words.next().unwrap_or("").to_ascii_uppercase();
        match keyword.as_str() {
            "FROM" => {
                let rest: Vec<&str> = words.filter(|w| !w.starts_with("--")).collect();
                let base = rest
                    .first()
                    .map(|b| b.to_ascii_lowercase())
                    .unwrap_or_default();
                if !stages.contains(&base) {
                    steps.push(Kind::Base);
                }
                if let Some(i) = rest.iter().position(|w| w.eq_ignore_ascii_case("as")) {
                    if let Some(name) = rest.get(i + 1) {
                        stages.push(name.to_ascii_lowercase());
                    }
                }
            }
            "RUN" | "COPY" | "ADD" | "WORKDIR" => steps.push(kind_of(&ins)),
            _ => {}
        }
    }
    steps
}

// ---------------------------------------------------------------- one step's numbers

#[derive(Debug, Default)]
struct StepState {
    /// Thousandths of this step, never decreasing.
    frac: u64,
    done: bool,
    // base image
    layers: HashMap<String, (u64, u64)>,
    extracted: BTreeSet<String>,
    // apt
    lists_bytes: u64,
    apt_need: Option<u64>,
    apt_got: u64,
    apt_total: Option<u64>,
    apt_unpacked: u64,
    apt_set_up: u64,
    // pip
    collected: u64,
    pip_bytes: u64,
    wheels_built: u64,
    // translation files
    files: Vec<String>,
    checked: u64,
}

impl StepState {
    fn advance(&mut self, f: u64) {
        self.frac = self.frac.max(f.min(1000));
    }
}

#[derive(Debug, Clone)]
struct Vertex {
    key: String,
    kind: Kind,
}

/// `#12 [deps 4/6] RUN ...` / `#7 [2/6] WORKDIR /app` -> (vertex, stage, i, n, instruction)
fn parse_header(line: &str) -> Option<(u64, String, u64, u64, String)> {
    let rest = line.strip_prefix('#')?;
    let (id, rest) = rest.split_once(' ')?;
    let id: u64 = id.parse().ok()?;
    let (inner, instruction) = rest.strip_prefix('[')?.split_once(']')?;
    let frac = inner.split_whitespace().last()?;
    let (a, b) = frac.split_once('/')?;
    let (a, b): (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
    let stage = inner[..inner.len() - frac.len()].trim().to_string();
    (b > 0 && a >= 1 && a <= b).then(|| (id, stage, a, b, instruction.trim().to_string()))
}

/// `#12 DONE 2.2s` / `#12 CACHED` -> (vertex, cached)
fn parse_finished(line: &str) -> Option<(u64, bool)> {
    let rest = line.strip_prefix('#')?;
    let (id, rest) = rest.split_once(' ')?;
    let id: u64 = id.parse().ok()?;
    match rest.split_whitespace().next()? {
        "DONE" => Some((id, false)),
        "CACHED" => Some((id, true)),
        _ => None,
    }
}

/// `#12 3.490 text` -> (12, "text"); `#12 text` -> (12, "text").
fn parse_body(line: &str) -> Option<(u64, &str)> {
    let rest = line.strip_prefix('#')?;
    let (id, rest) = rest.split_once(' ')?;
    let id: u64 = id.parse().ok()?;
    Some(match rest.split_once(' ') {
        Some((t, b)) if t.parse::<f64>().is_ok() => (id, b),
        _ => (id, rest),
    })
}

fn is_digest(s: &str) -> bool {
    let s = s.strip_prefix("sha256:").unwrap_or(s);
    s.len() >= 12 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Follows one build or download and says what it is doing.
#[derive(Debug)]
pub struct Tracker {
    subject: Subject,
    /// Sum of the weights of the build's steps (from its Dockerfile), plus saving.
    planned: u64,
    vertices: HashMap<u64, Vertex>,
    steps: HashMap<String, (Kind, StepState)>,
    best: u64,
    phrase: String,
}

impl Tracker {
    pub fn new(subject: Subject) -> Self {
        Tracker {
            subject,
            planned: 0,
            vertices: HashMap::new(),
            steps: HashMap::new(),
            best: 0,
            phrase: subject.label().to_string(),
        }
    }

    /// The build's steps from its Dockerfile (`dockerfile_steps`), so the total is known
    /// before the steps of a later stage show up.
    pub fn with_plan(mut self, steps: &[Kind]) -> Self {
        self.planned = steps.iter().map(|k| weight(*k)).sum::<u64>() + weight(Kind::Export);
        self
    }

    pub fn phrase(&self) -> &str {
        &self.phrase
    }

    /// Progress in thousandths: finished steps by weight, plus the running steps' own
    /// fractions. Never decreases.
    pub fn per_mille(&self) -> u64 {
        self.best
    }

    fn update_fraction(&mut self) {
        let seen: u64 = self.steps.values().map(|(k, _)| weight(*k)).sum();
        let total = seen.max(self.planned);
        let got: u64 = self
            .steps
            .values()
            .map(|(k, s)| weight(*k) * if s.done { 1000 } else { s.frac })
            .sum();
        if let Some(f) = got.checked_div(total) {
            self.best = self.best.max(f.min(1000));
        }
    }

    /// For a download (`docker compose pull`): everything belongs to one step.
    fn download_step(&mut self) -> &mut StepState {
        let kind = Kind::Base;
        &mut self
            .steps
            .entry("download".into())
            .or_insert_with(|| (kind, StepState::default()))
            .1
    }

    /// Takes one output line. Returns the phrase when it changed.
    pub fn feed(&mut self, line: &str) -> Option<String> {
        let line = line.trim_end();
        let before = self.phrase.clone();
        if let Some((id, stage, i, n, instruction)) = parse_header(line) {
            let kind = kind_of(&instruction);
            let key = format!("{stage}/{i}");
            self.vertices.insert(
                id,
                Vertex {
                    key: key.clone(),
                    kind,
                },
            );
            self.steps
                .entry(key)
                .or_insert_with(|| (kind, StepState::default()));
            self.phrase = describe(kind, self.subject, (i, n));
        } else if let Some((id, cached)) = parse_finished(line) {
            if let Some(v) = self.vertices.get(&id).cloned() {
                if let Some((_, s)) = self.steps.get_mut(&v.key) {
                    s.done = true;
                }
                if cached && v.kind == Kind::Base {
                    self.phrase =
                        format!("{} is already on this PC", capitalize(self.subject.base()));
                }
            }
        } else if let Some((id, body)) = parse_body(line) {
            if body.trim() == "exporting to image" {
                let key = "export".to_string();
                self.vertices.insert(
                    id,
                    Vertex {
                        key: key.clone(),
                        kind: Kind::Export,
                    },
                );
                self.steps
                    .entry(key)
                    .or_insert_with(|| (Kind::Export, StepState::default()));
                self.phrase = self.subject.saving().into();
            } else if let Some(v) = self.vertices.get(&id).cloned() {
                self.activity(&v, body.trim());
            }
        } else if matches!(self.subject, Subject::Reader | Subject::Helper) {
            self.pull_line(line.trim());
        }
        self.update_fraction();
        (self.phrase != before).then(|| self.phrase.clone())
    }

    fn activity(&mut self, v: &Vertex, t: &str) {
        let subject = self.subject;
        let Some((_, s)) = self.steps.get_mut(&v.key) else {
            return;
        };
        let mut words = t.split_whitespace();
        let first = words.next().unwrap_or("");
        match v.kind {
            Kind::Base => {
                // `sha256:<d> 1.05GB / 3.22GB 12.3s` and `extracting sha256:<d> 4.1s done`
                if first == "extracting" {
                    if let Some(d) = words.next().filter(|d| is_digest(d)) {
                        if t.ends_with(" done") {
                            s.extracted.insert(d.to_string());
                        }
                        let n = s.layers.len().max(s.extracted.len()) as u64;
                        let k = s.extracted.len() as u64;
                        s.advance(800 + (200 * k).checked_div(n).unwrap_or(0));
                        let what = format!("Unpacking {}", subject.base());
                        self.phrase = if n > 0 {
                            format!("{what}: part {} of {n}", (k + 1).min(n))
                        } else {
                            what
                        };
                    }
                } else if is_digest(first) {
                    let rest: Vec<&str> = words.collect();
                    if let Some(slash) = rest.iter().position(|w| *w == "/") {
                        let cur = slash.checked_sub(1).and_then(|i| rest.get(i));
                        let tot = rest.get(slash + 1);
                        if let (Some(c), Some(tt)) = (cur, tot) {
                            if let (Some(c), Some(tt)) = (
                                parse_size(c, Units::Decimal),
                                parse_size(tt, Units::Decimal),
                            ) {
                                let e = s.layers.entry(first.to_string()).or_insert((0, 0));
                                e.0 = e.0.max(c);
                                e.1 = e.1.max(tt);
                                let (got, total) = s
                                    .layers
                                    .values()
                                    .fold((0, 0), |(g, t), (c, tt)| (g + (*c).min(*tt), t + tt));
                                // A growing total (layers announced later) can't move the
                                // bar back: `advance` keeps the highest.
                                s.advance((800 * got).checked_div(total).unwrap_or(0));
                                if total >= 1_000_000 {
                                    self.phrase = format!(
                                        "Downloading {}: {} of {}",
                                        subject.base(),
                                        fmt_size(got),
                                        fmt_size(total)
                                    );
                                }
                            }
                        }
                    }
                }
            }
            Kind::SystemPackages | Kind::Software => {
                if !apt_line(s, t, &mut self.phrase) && v.kind == Kind::Software {
                    pip_line(s, t, &mut self.phrase, "translation software");
                }
            }
            Kind::GpuLibrary => {
                if let Some(size) = wheel_size(t) {
                    s.advance(100);
                    self.phrase = format!(
                        "Downloading a graphics library for the translator: {}",
                        fmt_size(size)
                    );
                } else if t.starts_with("Installing collected packages") {
                    s.advance(800);
                    self.phrase = "Installing a graphics library for the translator".into();
                } else if t.starts_with("Successfully installed") {
                    s.advance(950);
                }
            }
            Kind::OptionalFiles | Kind::TranslationFiles => files_line(s, t, &mut self.phrase),
            Kind::Fixes => {
                if first == "applying" {
                    s.checked += 1;
                    s.advance(500);
                    self.phrase = format!("Applying Biboo's fixes: {} applied", s.checked);
                }
            }
            _ => {}
        }
    }

    /// `docker compose --progress plain pull`: per-layer `Downloading [===>  ] 1.2MB/30MB`
    /// lines (moby's jsonmessage format). Not captured from a real run yet.
    fn pull_line(&mut self, t: &str) {
        let subject = self.subject;
        let mut words = t.split_whitespace();
        let Some(id) = words.next().filter(|w| is_digest(w)) else {
            return;
        };
        let rest: Vec<&str> = words.collect();
        let status = rest.first().copied().unwrap_or("");
        let counts = rest
            .last()
            .and_then(|p| p.split_once('/'))
            .and_then(|(a, b)| {
                Some((
                    parse_size(a, Units::Decimal)?,
                    parse_size(b, Units::Decimal)?,
                ))
            });
        let s = self.download_step();
        match (status, counts) {
            ("Downloading", Some((a, b))) => {
                let e = s.layers.entry(id.to_string()).or_insert((0, 0));
                e.0 = e.0.max(a);
                e.1 = e.1.max(b);
                let (got, total) = s
                    .layers
                    .values()
                    .fold((0, 0), |(g, t), (c, tt)| (g + (*c).min(*tt), t + tt));
                s.advance((800 * got).checked_div(total).unwrap_or(0));
                self.phrase = format!(
                    "Downloading {}: {} of {}",
                    subject.base(),
                    fmt_size(got),
                    fmt_size(total)
                );
            }
            ("Pull", _) => {
                s.extracted.insert(id.to_string());
                let n = s.layers.len().max(1) as u64;
                s.advance(800 + 200 * (s.extracted.len() as u64).min(n) / n);
            }
            ("Extracting", _) => {
                self.phrase = format!("Unpacking {}", subject.base());
            }
            _ => {}
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// `Downloading x.whl (581.2 MB)` -> bytes (not the `.metadata` lines).
fn wheel_size(t: &str) -> Option<u64> {
    if !t.starts_with("Downloading ") || !t.contains(".whl (") || t.contains(".metadata") {
        return None;
    }
    t.rsplit_once('(')
        .and_then(|(_, s)| s.strip_suffix(')'))
        .and_then(|s| parse_size(s, Units::Decimal))
}

/// apt-get update/install lines. Returns false when the line isn't apt's.
fn apt_line(s: &mut StepState, t: &str, phrase: &mut String) -> bool {
    if let Some(rest) = t.strip_prefix("Need to get ") {
        if let Some(b) = rest
            .split(" of archives")
            .next()
            .and_then(|x| parse_size(x, Units::Decimal))
        {
            s.apt_need = Some(b);
            *phrase = format!("Downloading system packages: 0 B of {}", fmt_size(b));
        }
        return true;
    }
    if t.contains(" upgraded, ") && t.contains(" newly installed") {
        let n: Vec<u64> = t
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|n| n.parse().ok())
            .take(2)
            .collect();
        if n.len() == 2 {
            s.apt_total = Some(n[0] + n[1]);
        }
        return true;
    }
    if t.starts_with("Get:") {
        let size = t
            .rsplit_once('[')
            .and_then(|(_, x)| x.strip_suffix(']'))
            .and_then(|x| parse_size(x, Units::Decimal))
            .unwrap_or(0);
        match s.apt_need {
            // Package lists come before apt knows what to download.
            None => {
                s.lists_bytes += size;
                *phrase = format!("Downloading package lists: {}", fmt_size(s.lists_bytes));
            }
            Some(need) => {
                s.apt_got = (s.apt_got + size).min(need);
                s.advance((300 * s.apt_got).checked_div(need).unwrap_or(0));
                *phrase = format!(
                    "Downloading system packages: {} of {}",
                    fmt_size(s.apt_got),
                    fmt_size(need)
                );
            }
        }
        return true;
    }
    if let Some(total) = s.apt_total {
        if t.starts_with("Unpacking ") {
            // Unpacking and setting up are interleaved (the first packages are set up
            // before the rest is unpacked), so both counts move the same 70%.
            s.apt_unpacked = (s.apt_unpacked + 1).min(total);
            s.advance(300 + 350 * (s.apt_unpacked + s.apt_set_up) / total.max(1));
            *phrase = format!(
                "Installing system packages: {} of {total} unpacked",
                s.apt_unpacked
            );
            return true;
        }
        if t.starts_with("Setting up ") {
            s.apt_set_up = (s.apt_set_up + 1).min(total);
            s.advance(300 + 350 * (s.apt_unpacked + s.apt_set_up) / total.max(1));
            *phrase = format!(
                "Installing system packages: {} of {total} set up",
                s.apt_set_up
            );
            return true;
        }
    }
    if t.starts_with("Removing ") {
        s.advance(900);
        *phrase = "Removing build tools".into();
        return true;
    }
    false
}

/// pip lines. The real output has no up-front total (its "Installing collected packages"
/// line is cut into pieces by BuildKit), so counts and bytes are shown as they grow and
/// the step's fraction moves at pip's own phases.
fn pip_line(s: &mut StepState, t: &str, phrase: &mut String, what: &str) {
    if t.starts_with("Collecting ") {
        s.collected += 1;
        s.advance(50);
    } else if let Some(size) = wheel_size(t) {
        s.pip_bytes += size;
        s.advance(100);
    } else if t.starts_with("Building wheel for ") && t.contains("finished") {
        s.wheels_built += 1;
        s.advance(500);
        *phrase = format!(
            "Building {what} from source: {} built",
            plural(s.wheels_built, "package", "packages")
        );
        return;
    } else if t.starts_with("Installing collected packages") {
        s.advance(600);
        *phrase = format!("Installing {what}");
        return;
    } else if t.starts_with("Successfully installed") {
        s.advance(850);
        *phrase = "Checking the installed software".into();
        return;
    } else {
        return;
    }
    *phrase = if s.pip_bytes > 0 {
        format!(
            "Getting {what}: {}, {} downloaded",
            plural(s.collected, "package", "packages"),
            fmt_size(s.pip_bytes)
        )
    } else {
        format!(
            "Getting {what}: {}",
            plural(s.collected, "package", "packages")
        )
    };
}

/// Translation files (our verify script and the translator's own preparation script):
/// tqdm lines `name:  45%|####  | 694M/1.51G [00:52<00:48, 18.4MiB/s]`, `-- ensuring X`,
/// `-- Verifying: OK!`, `-- Extracting files`, `models OK: 20 files`.
fn files_line(s: &mut StepState, t: &str, phrase: &mut String) {
    if let Some((name, after)) = t.split_once("%|") {
        let file = name
            .rsplit_once(':')
            .map(|(n, _)| n.trim())
            .unwrap_or("")
            .to_string();
        let counts = after
            .split_once('|')
            .map(|(_, r)| r.trim())
            .and_then(|r| r.split_whitespace().next())
            .and_then(|c| c.split_once('/'))
            .and_then(|(a, b)| {
                Some((parse_size(a, Units::Binary)?, parse_size(b, Units::Binary)?))
            });
        if let Some((a, b)) = counts {
            if !file.is_empty() && !s.files.contains(&file) {
                s.files.push(file);
            }
            // How many files there will be isn't in the output, so the step's fraction
            // follows the real bytes of each file along a curve that keeps room for more:
            // each finished file takes 15% of what is left.
            let files_done = s.files.len().saturating_sub(1) as f64;
            let of_this = if b > 0 {
                (a as f64 / b as f64).min(1.0)
            } else {
                0.0
            };
            s.advance((1000.0 * (1.0 - 0.85f64.powf(files_done + of_this))) as u64);
            *phrase = format!(
                "Downloading translation file {}: {} of {}",
                s.files.len().max(1),
                fmt_size(a),
                fmt_size(b)
            );
        }
        return;
    }
    if t.starts_with("-- ensuring ") || t.starts_with("-- Verifying: OK") {
        s.checked += 1;
        s.advance(50);
        *phrase = format!("Checking translation files: {} checked", s.checked);
    } else if t.starts_with("-- Extracting files") {
        *phrase = "Unpacking translation files".into();
    } else if let Some(n) = t
        .strip_prefix("models OK: ")
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
    {
        s.advance(950);
        *phrase = format!("Translation files checked: {}", plural(n, "file", "files"));
    }
}

// ---------------------------------------------------------------- pacing of log lines

pub const PACE: Duration = Duration::from_secs(1);

/// The kind of a line: the phrase without its numbers, so "Installing system packages:
/// 141 of 331 set up" and "...: 142 of 331 set up" are the same step and only paced.
fn line_kind(line: &str) -> String {
    line.split([':', '('])
        .next()
        .unwrap_or(line)
        .trim()
        .to_string()
}

/// Paces lines for the installer's details list: a new kind of line at once, updates of
/// the same kind at most once per `PACE` (the newest is kept and written by `tick`), and
/// never the same line twice. Nothing is written that the output didn't say.
#[derive(Debug)]
pub struct LineGate {
    last: Option<String>,
    last_at: Instant,
    pending: Option<String>,
    kind: String,
}

impl LineGate {
    pub fn new(now: Instant) -> Self {
        LineGate {
            last: None,
            last_at: now,
            pending: None,
            kind: String::new(),
        }
    }

    pub fn offer(&mut self, line: String, now: Instant) -> Option<String> {
        if self.last.as_deref() == Some(line.as_str()) {
            self.pending = None;
            return None;
        }
        let k = line_kind(&line);
        if k != self.kind {
            self.kind = k;
            return self.emit(line, now);
        }
        if now.duration_since(self.last_at) >= PACE {
            return self.emit(line, now);
        }
        self.pending = Some(line);
        None
    }

    /// A held-back update, once `PACE` has passed.
    pub fn tick(&mut self, now: Instant) -> Option<String> {
        if now.duration_since(self.last_at) < PACE {
            return None;
        }
        let p = self.pending.take()?;
        self.emit(p, now)
    }

    fn emit(&mut self, line: String, now: Instant) -> Option<String> {
        self.pending = None;
        self.last = Some(line.clone());
        self.last_at = now;
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRANSLATOR_DOCKERFILE: &str = include_str!("../../../images/translator/Dockerfile");
    const WATCHER_DOCKERFILE: &str = include_str!("../../../services/biboo/Dockerfile");

    /// Real build output (see fixtures/README.md): the part of the build, what was being
    /// built, docker's lines, and the lines the user gets for them.
    pub(crate) const REAL: [(&str, Subject, &str, &str); 9] = [
        (
            "start of a build",
            Subject::Translator,
            include_str!("../fixtures/real-compose-start.txt"),
            include_str!("../fixtures/real-compose-start.expected.txt"),
        ),
        (
            "source",
            Subject::Translator,
            include_str!("../fixtures/real-source.txt"),
            include_str!("../fixtures/real-source.expected.txt"),
        ),
        (
            "system packages",
            Subject::Translator,
            include_str!("../fixtures/real-apt.txt"),
            include_str!("../fixtures/real-apt.expected.txt"),
        ),
        (
            "translation software",
            Subject::Translator,
            include_str!("../fixtures/real-pip.txt"),
            include_str!("../fixtures/real-pip.expected.txt"),
        ),
        (
            "graphics library",
            Subject::Translator,
            include_str!("../fixtures/real-gpu-library.txt"),
            include_str!("../fixtures/real-gpu-library.expected.txt"),
        ),
        (
            "optional translation files",
            Subject::Translator,
            include_str!("../fixtures/real-optional-files.txt"),
            include_str!("../fixtures/real-optional-files.expected.txt"),
        ),
        (
            "translation files",
            Subject::Translator,
            include_str!("../fixtures/real-models.txt"),
            include_str!("../fixtures/real-models.expected.txt"),
        ),
        (
            "saving",
            Subject::Translator,
            include_str!("../fixtures/real-export.txt"),
            include_str!("../fixtures/real-export.expected.txt"),
        ),
        (
            "watcher",
            Subject::Watcher,
            include_str!("../fixtures/watcher-build.txt"),
            include_str!("../fixtures/watcher-build.expected.txt"),
        ),
    ];

    fn plan(subject: Subject) -> Vec<Kind> {
        match subject {
            Subject::Watcher => dockerfile_steps(WATCHER_DOCKERFILE),
            _ => dockerfile_steps(TRANSLATOR_DOCKERFILE),
        }
    }

    /// Every phrase change, in order.
    pub(crate) fn replay(subject: Subject, text: &str) -> (Vec<String>, Vec<u64>) {
        let mut t = Tracker::new(subject).with_plan(&plan(subject));
        let mut lines = Vec::new();
        let mut fractions = Vec::new();
        for l in text.lines() {
            if let Some(p) = t.feed(l) {
                lines.push(p);
            }
            fractions.push(t.per_mille());
        }
        (lines, fractions)
    }

    /// The whole of what the user is shown for each real excerpt, line for line.
    #[test]
    fn real_output_gives_the_expected_lines() {
        for (name, subject, text, expected) in REAL {
            let (mut lines, _) = replay(subject, text);
            lines.dedup();
            let expected: Vec<&str> = expected.lines().collect();
            assert!(!expected.is_empty(), "{name}: no expected lines");
            assert_eq!(lines, expected, "{name}");
        }
    }

    #[test]
    fn every_real_phase_says_what_it_is_doing() {
        for (name, subject, text, _) in REAL {
            let (lines, _) = replay(subject, text);
            assert!(!lines.is_empty(), "{name}: no line for the user");
            let numbered = lines
                .iter()
                .filter(|l| l.chars().any(|c| c.is_ascii_digit()))
                .count();
            // Docker prints no sizes or counts for these three (the watcher's steps were
            // all already built).
            if !matches!(name, "source" | "saving" | "watcher") {
                assert!(numbered > 0, "{name}: no real numbers in {lines:#?}");
            }
        }
    }

    #[test]
    fn nothing_raw_reaches_the_user() {
        for (name, subject, text, _) in REAL {
            let (lines, _) = replay(subject, text);
            for l in &lines {
                let lower = l.to_ascii_lowercase();
                for raw in [
                    "sha256",
                    "#",
                    "lama",
                    "pip",
                    "layer",
                    "apt",
                    "/app",
                    "http",
                    "docker",
                    "jparacrawl",
                    "sugoi",
                    "nvidia",
                    "cublas",
                    ".zip",
                    ".whl",
                    "safetensors",
                    "wheel",
                    "venv",
                    "tar ",
                    "buildkit",
                    "stage",
                    "[",
                ] {
                    assert!(!lower.contains(raw), "{name}: {l:?} contains {raw:?}");
                }
                assert!(
                    !l.split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|w| w.len() >= 12 && w.chars().all(|c| c.is_ascii_hexdigit())),
                    "{name}: {l:?} has an id"
                );
            }
        }
    }

    #[test]
    fn progress_never_goes_back() {
        for (name, subject, text, _) in REAL {
            let (_, f) = replay(subject, text);
            assert!(f.windows(2).all(|w| w[0] <= w[1]), "{name}: {f:?}");
        }
        // The base image's total grows as layers are announced (buildkit's status lines,
        // `printer.go`): the bar holds instead of going back.
        let mut t = Tracker::new(Subject::Translator).with_plan(&plan(Subject::Translator));
        t.feed("#7 [deps 1/6] FROM docker.io/pytorch/pytorch:2.14.1");
        t.feed("#7 sha256:aaaaaaaaaaaaaaaa 900.00MB / 1.00GB 9.0s");
        let before = t.per_mille();
        assert!(before > 0);
        t.feed("#7 sha256:bbbbbbbbbbbbbbbb 0B / 3.00GB 9.1s");
        assert!(
            t.per_mille() >= before,
            "a new layer must not move the bar back"
        );
        assert_eq!(
            t.phrase(),
            "Downloading the translation engine's base: 900 MB of 4.0 GB"
        );
    }

    #[test]
    fn the_plan_comes_from_the_dockerfiles() {
        let t = dockerfile_steps(TRANSLATOR_DOCKERFILE);
        assert_eq!(t.len(), 19, "6 + 13 steps");
        for k in [
            Kind::Base,
            Kind::SystemPackages,
            Kind::Software,
            Kind::GpuLibrary,
            Kind::OptionalFiles,
            Kind::TranslationFiles,
            Kind::Fixes,
        ] {
            assert!(t.contains(&k), "{k:?}");
        }
        assert_eq!(dockerfile_steps(WATCHER_DOCKERFILE).len(), 6);
        assert!(dockerfile_steps(WATCHER_DOCKERFILE).contains(&Kind::WatcherPackages));
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1.05GB", Units::Decimal), Some(1_050_000_000));
        assert_eq!(parse_size("581.2 MB", Units::Decimal), Some(581_200_000));
        assert_eq!(parse_size("1184 kB", Units::Decimal), Some(1_184_000));
        assert_eq!(parse_size("1.51G", Units::Binary), Some(1_621_350_154));
        assert_eq!(parse_size("x", Units::Decimal), None);
        assert_eq!(fmt_size(2_100_000_000), "2.1 GB");
        assert_eq!(fmt_size(581_200_000), "581 MB");
        assert_eq!(fmt_size(350_000), "350 kB");
    }

    #[test]
    fn lines_are_paced_and_never_repeated() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut g = LineGate::new(t0);
        assert!(g
            .offer("Installing system packages".into(), at(0))
            .is_some());
        assert_eq!(g.offer("Installing system packages".into(), at(10)), None);
        // The same step with numbers: an update, held back until a second has passed.
        assert_eq!(
            g.offer("Installing system packages: 1 of 331 set up".into(), at(20)),
            None
        );
        for n in 2..=50 {
            g.offer(
                format!("Installing system packages: {n} of 331 set up"),
                at(20 + n * 10),
            );
        }
        assert_eq!(g.tick(at(600)), None, "not a second yet");
        assert_eq!(
            g.tick(at(1_100)).as_deref(),
            Some("Installing system packages: 50 of 331 set up")
        );
        assert_eq!(g.tick(at(5_000)), None, "nothing new: nothing written");
    }
}
