//! What an image build or download is doing, in plain words, from docker's output.
//!
//! The raw lines (buildkit `--progress plain`, apt, pip, model downloads, compose pull)
//! go to the setup log as before. From them this module makes the lines the installer
//! log and the Repair screen show: a small set of fixed phrases with real numbers
//! ("Installing system packages: 142 of 331"), never a raw line, hash or internal name,
//! and a step fraction that never goes back. `LineGate` paces those lines for the
//! installer log (about one a second, no duplicates) and adds a heartbeat with the real
//! elapsed time when nothing new happened for a while.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use crate::fsutil::human_bytes;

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
    fn base(self) -> &'static str {
        match self {
            Subject::Watcher => "the watcher's base system",
            Subject::Translator => "the translator's base system",
            Subject::Reader => "the reader",
            Subject::Helper => "the reader's page helper",
        }
    }
}

#[derive(Debug, Default)]
struct Stage {
    total: u64,
    done: BTreeSet<u64>,
}

/// The number of build steps buildkit shows for a Dockerfile (`[stage n/total]`, summed
/// over the stages): `FROM <image>`, `RUN`, `COPY`, `ADD` and `WORKDIR` are steps;
/// `FROM <earlier stage>` and the other instructions are not. Known before the build
/// starts, so the fraction doesn't stall when a later stage shows up.
pub fn dockerfile_steps(text: &str) -> u64 {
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
    let mut steps = 0;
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
                    steps += 1;
                }
                if let Some(i) = rest.iter().position(|w| w.eq_ignore_ascii_case("as")) {
                    if let Some(name) = rest.get(i + 1) {
                        stages.push(name.to_ascii_lowercase());
                    }
                }
            }
            "RUN" | "COPY" | "ADD" | "WORKDIR" => steps += 1,
            _ => {}
        }
    }
    steps
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Follows one build or download.
#[derive(Debug)]
pub struct Tracker {
    subject: Subject,
    /// Steps of the whole build, when known from its Dockerfile.
    expected_steps: u64,
    /// buildkit vertex `#N` -> (stage, step index)
    vertices: HashMap<u64, (String, u64)>,
    stages: BTreeMap<String, Stage>,
    /// Highest fraction reported, in thousandths: never goes back.
    best: u64,
    /// Image layers: id -> (downloaded, size) in bytes.
    layers: HashMap<String, (u64, u64)>,
    apt_need: Option<u64>,
    apt_got: u64,
    apt_total: Option<u64>,
    apt_unpacked: u64,
    apt_set_up: u64,
    pip_collected: u64,
    pip_bytes: u64,
    models_checked: u64,
    phrase: String,
}

/// `12.3MB`, `1.51G`, `581.2 MB`, `4.63kB`, `1184 kB` -> bytes (binary units, like the
/// rest of Biboo's sizes).
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    let mult = match unit.trim().trim_end_matches("iB").trim_end_matches('B') {
        "" => 1.0,
        "k" | "K" => 1024.0,
        "M" => 1024.0 * 1024.0,
        "G" => 1024.0 * 1024.0 * 1024.0,
        "T" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((n * mult) as u64)
}

/// `#12 [deps 4/6] RUN ...` / `#7 [2/6] WORKDIR /app` -> (vertex, stage, index, total)
fn parse_header(line: &str) -> Option<(u64, String, u64, u64)> {
    let rest = line.strip_prefix('#')?;
    let (id, rest) = rest.split_once(' ')?;
    let id: u64 = id.parse().ok()?;
    let inner = rest.strip_prefix('[')?.split_once(']')?.0;
    let frac = inner.split_whitespace().last()?;
    let (a, b) = frac.split_once('/')?;
    let (a, b): (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
    let stage = inner[..inner.len() - frac.len()].trim().to_string();
    (b > 0 && a >= 1 && a <= b).then_some((id, stage, a, b))
}

/// `#12 DONE 2.2s` / `#12 CACHED` -> vertex
fn parse_finished(line: &str) -> Option<u64> {
    let rest = line.strip_prefix('#')?;
    let (id, rest) = rest.split_once(' ')?;
    let word = rest.split_whitespace().next()?;
    matches!(word, "DONE" | "CACHED").then(|| id.parse().ok())?
}

/// The text of a vertex's output line, without `#12 3.490 `.
fn body(line: &str) -> &str {
    let Some(rest) = line.strip_prefix('#') else {
        return line;
    };
    let Some((_, rest)) = rest.split_once(' ') else {
        return "";
    };
    match rest.split_once(' ') {
        Some((t, b)) if t.parse::<f64>().is_ok() => b,
        _ => rest,
    }
}

fn is_hex_id(s: &str) -> bool {
    let s = s.strip_prefix("sha256:").unwrap_or(s);
    s.len() >= 12 && s.chars().all(|c| c.is_ascii_hexdigit())
}

impl Tracker {
    pub fn new(subject: Subject) -> Self {
        Tracker {
            subject,
            expected_steps: 0,
            vertices: HashMap::new(),
            stages: BTreeMap::new(),
            best: 0,
            layers: HashMap::new(),
            apt_need: None,
            apt_got: 0,
            apt_total: None,
            apt_unpacked: 0,
            apt_set_up: 0,
            pip_collected: 0,
            pip_bytes: 0,
            models_checked: 0,
            phrase: subject.label().to_string(),
        }
    }

    /// The build's step count from its Dockerfile (`dockerfile_steps`).
    pub fn with_steps(mut self, steps: u64) -> Self {
        self.expected_steps = steps;
        self
    }

    /// The current phrase.
    pub fn phrase(&self) -> &str {
        &self.phrase
    }

    /// Finished steps out of the build's steps, in thousandths; never decreases (output
    /// of parallel steps arrives out of order, and without the Dockerfile's count a stage
    /// that shows up later adds steps).
    pub fn per_mille(&self) -> u64 {
        self.best
    }

    fn update_fraction(&mut self) {
        let seen: u64 = self.stages.values().map(|s| s.total).sum();
        let total = seen.max(self.expected_steps);
        let done: u64 = self.stages.values().map(|s| s.done.len() as u64).sum();
        if let Some(f) = (done * 1000).checked_div(total) {
            self.best = self.best.max(f.min(1000));
        }
    }

    /// Takes one output line. Returns the phrase when it changed.
    pub fn feed(&mut self, line: &str) -> Option<String> {
        let line = line.trim_end();
        let before = self.phrase.clone();
        if let Some((id, stage, idx, total)) = parse_header(line) {
            let s = self.stages.entry(stage.clone()).or_default();
            s.total = s.total.max(total);
            self.vertices.insert(id, (stage, idx));
            self.phrase = self.subject.label().to_string();
            self.update_fraction();
        } else if let Some(id) = parse_finished(line) {
            if let Some((stage, idx)) = self.vertices.get(&id).cloned() {
                if let Some(s) = self.stages.get_mut(&stage) {
                    s.done.insert(idx);
                }
                self.update_fraction();
            }
        } else {
            self.activity(body(line));
        }
        (self.phrase != before).then(|| self.phrase.clone())
    }

    fn activity(&mut self, text: &str) {
        let t = text.trim();
        let mut words = t.split_whitespace();
        let first = words.next().unwrap_or("");

        // Image layers: buildkit `sha256:<id> 1.2GB / 3.1GB 12.3s`, compose pull
        // `<id> Downloading [==>  ]  1.2MB/30MB`.
        if is_hex_id(first) {
            let rest: Vec<&str> = words.collect();
            if let Some(slash) = rest.iter().position(|w| *w == "/") {
                if let (Some(a), Some(b)) = (
                    slash.checked_sub(1).and_then(|i| rest.get(i)),
                    rest.get(slash + 1),
                ) {
                    if let (Some(a), Some(b)) = (parse_size(a), parse_size(b)) {
                        self.layer(first, a, b);
                        return;
                    }
                }
            }
            if rest.first() == Some(&"Downloading") {
                if let Some((a, b)) = rest.last().and_then(|p| p.split_once('/')) {
                    if let (Some(a), Some(b)) = (parse_size(a), parse_size(b)) {
                        self.layer(first, a, b);
                        return;
                    }
                }
            }
            if rest.first() == Some(&"Extracting") {
                self.phrase = format!("Unpacking {}", self.subject.base());
            }
            return;
        }
        if first == "extracting" && words.next().is_some_and(is_hex_id) {
            self.phrase = format!("Unpacking {}", self.subject.base());
            return;
        }

        // apt
        if let Some(size) = t
            .strip_prefix("Need to get ")
            .and_then(|r| r.split(" of archives").next())
        {
            if let Some(b) = parse_size(&size.replace(' ', "")) {
                self.apt_need = Some(b);
                self.phrase = format!("This step downloads about {}.", human_bytes(b));
            }
            return;
        }
        if t.contains(" upgraded, ") && t.contains(" newly installed") {
            let n: Vec<u64> = t
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|n| n.parse().ok())
                .take(2)
                .collect();
            if n.len() == 2 {
                self.apt_total = Some(n[0] + n[1]);
            }
            return;
        }
        if first.starts_with("Get:") {
            if let Some(need) = self.apt_need {
                if let Some(size) = t
                    .rsplit_once('[')
                    .and_then(|(_, s)| s.strip_suffix(']'))
                    .and_then(|s| parse_size(&s.replace(' ', "")))
                {
                    self.apt_got = (self.apt_got + size).min(need);
                    self.phrase = format!(
                        "Downloading system packages: {} of {}",
                        human_bytes(self.apt_got),
                        human_bytes(need)
                    );
                }
            }
            return;
        }
        // One phrase for both of apt's phases, so the line is paced instead of
        // alternating between two kinds.
        if let Some(total) = self.apt_total {
            if first == "Unpacking" {
                self.apt_unpacked = (self.apt_unpacked + 1).min(total);
                self.phrase = format!(
                    "Installing system packages: {} of {total} unpacked",
                    self.apt_unpacked
                );
                return;
            }
            if t.starts_with("Setting up ") {
                self.apt_set_up = (self.apt_set_up + 1).min(total);
                self.phrase = format!(
                    "Installing system packages: {} of {total} set up",
                    self.apt_set_up
                );
                return;
            }
        }

        // pip
        if first == "Collecting" {
            self.pip_collected += 1;
            self.phrase = format!(
                "Getting translation software: {}",
                plural(self.pip_collected, "package", "packages")
            );
            return;
        }
        if first == "Downloading" && t.contains(".whl (") && !t.contains(".metadata") {
            if let Some(size) = t
                .rsplit_once('(')
                .and_then(|(_, s)| s.strip_suffix(')'))
                .and_then(|s| parse_size(&s.replace(' ', "")))
            {
                self.pip_bytes += size;
                self.phrase = format!(
                    "Downloading translation software: {}",
                    human_bytes(self.pip_bytes)
                );
            }
            return;
        }
        if let Some(list) = t.strip_prefix("Installing collected packages:") {
            let n = list.split(',').filter(|p| !p.trim().is_empty()).count() as u64;
            self.phrase = format!(
                "Installing translation software: {}",
                plural(n, "package", "packages")
            );
            return;
        }
        if t.starts_with("Successfully installed ") {
            self.phrase = "Translation software installed".into();
            return;
        }

        // Translation files (models): tqdm `name.zip:  12%|...| 189M/1.51G [00:31<...]`.
        if let Some((_, after)) = t.split_once("%|") {
            if let Some(counts) = after
                .split_once('|')
                .map(|(_, r)| r.trim())
                .and_then(|r| r.split_whitespace().next())
            {
                if let Some((a, b)) = counts.split_once('/') {
                    if let (Some(a), Some(b)) = (parse_size(a), parse_size(b)) {
                        self.phrase = format!(
                            "Downloading translation files: {} of {}",
                            human_bytes(a),
                            human_bytes(b)
                        );
                        return;
                    }
                }
            }
        }
        if t.starts_with("-- ensuring ") {
            self.models_checked += 1;
            self.phrase = format!(
                "Checking translation files: {} checked",
                self.models_checked
            );
            return;
        }
        if t.starts_with("-- Extracting files") {
            self.phrase = "Unpacking translation files".into();
            return;
        }
        if let Some(n) = t
            .strip_prefix("models OK: ")
            .and_then(|r| r.split_whitespace().next())
        {
            if n.parse::<u64>().is_ok() {
                self.phrase = format!("Translation files checked: {n} files");
            }
        }
    }

    fn layer(&mut self, id: &str, done: u64, size: u64) {
        let e = self.layers.entry(id.to_string()).or_insert((0, 0));
        e.0 = e.0.max(done);
        e.1 = e.1.max(size);
        let (got, total) = self
            .layers
            .values()
            .fold((0u64, 0u64), |(g, t), (d, s)| (g + (*d).min(*s), t + s));
        // Config blobs of a few bytes come first; "0 KB of 1 KB" says nothing.
        if total < 1024 * 1024 {
            return;
        }
        self.phrase = format!(
            "Downloading {}: {} of {}",
            self.subject.base(),
            human_bytes(got),
            human_bytes(total)
        );
    }
}

// ---------------------------------------------------------------- pacing

/// `45 s`, `2 min 10 s`, `1 h 3 min`.
pub fn format_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

pub const PACE: Duration = Duration::from_secs(1);
pub const HEARTBEAT: Duration = Duration::from_secs(10);

/// The kind of a line: the phrase without its numbers, so "Installing system packages:
/// 141 of 331" and "...: 142 of 331" are the same step and only paced.
fn kind(line: &str) -> String {
    line.split([':', '('])
        .next()
        .unwrap_or(line)
        .trim()
        .to_string()
}

/// Paces lines for the installer log: a new kind of line at once, updates of the same
/// kind at most once per `PACE` (the newest is kept and written later), no duplicates,
/// and after `HEARTBEAT` without a line, "Still working on this step (<elapsed>)".
#[derive(Debug)]
pub struct LineGate {
    last: Option<String>,
    last_at: Instant,
    pending: Option<String>,
    kind: String,
    kind_since: Instant,
}

impl LineGate {
    pub fn new(now: Instant) -> Self {
        LineGate {
            last: None,
            last_at: now,
            pending: None,
            kind: String::new(),
            kind_since: now,
        }
    }

    /// A new line; returns what to write now.
    pub fn offer(&mut self, line: String, now: Instant) -> Option<String> {
        if self.last.as_deref() == Some(line.as_str()) {
            self.pending = None;
            return None;
        }
        let k = kind(&line);
        if k != self.kind {
            self.kind = k;
            self.kind_since = now;
            return self.emit(line, now);
        }
        if now.duration_since(self.last_at) >= PACE {
            return self.emit(line, now);
        }
        self.pending = Some(line);
        None
    }

    /// Called about once a second: a held-back update, or the heartbeat.
    pub fn tick(&mut self, now: Instant) -> Option<String> {
        if let Some(p) = self.pending.take() {
            if now.duration_since(self.last_at) >= PACE {
                return self.emit(p, now);
            }
            self.pending = Some(p);
            return None;
        }
        if self.last.is_some() && now.duration_since(self.last_at) >= HEARTBEAT {
            self.last_at = now;
            return Some(format!(
                "Still working on this step ({})",
                format_elapsed(now.duration_since(self.kind_since))
            ));
        }
        None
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

    const TRANSLATOR_BUILD: &str = include_str!("../fixtures/translator-build.txt");
    const WATCHER_BUILD: &str = include_str!("../fixtures/watcher-build.txt");
    const READER_PULL: &str = include_str!("../fixtures/reader-pull.txt");
    const TRANSLATOR_DOCKERFILE: &str = include_str!("../../../images/translator/Dockerfile");
    const WATCHER_DOCKERFILE: &str = include_str!("../../../services/biboo/Dockerfile");

    fn phrases(subject: Subject, fixture: &str) -> (Vec<String>, Vec<u64>) {
        let steps = match subject {
            Subject::Translator => dockerfile_steps(TRANSLATOR_DOCKERFILE),
            Subject::Watcher => dockerfile_steps(WATCHER_DOCKERFILE),
            _ => 0,
        };
        let mut t = Tracker::new(subject).with_steps(steps);
        let mut lines = vec![t.phrase().to_string()];
        let mut fractions = vec![];
        for l in fixture.lines() {
            if let Some(p) = t.feed(l) {
                lines.push(p);
            }
            fractions.push(t.per_mille());
        }
        (lines, fractions)
    }

    #[test]
    fn progress_never_goes_back_on_interleaved_output() {
        // The fixture is real buildkit output of the translator image: two stages
        // (deps 1-6, stage-1 1-13), steps that start out of order (ADD 3/6 before
        // apt 2/6) and interleave.
        for (subject, fixture) in [
            (Subject::Translator, TRANSLATOR_BUILD),
            (Subject::Watcher, WATCHER_BUILD),
        ] {
            let (_, f) = phrases(subject, fixture);
            assert!(f.windows(2).all(|w| w[0] <= w[1]), "{subject:?}: {f:?}");
            assert_eq!(*f.last().unwrap(), 1000, "{subject:?} ends complete");
        }
        // With the Dockerfile's step count the fraction doesn't stall at the end of the
        // first stage: the model downloads (second stage) happen well before 100%.
        assert_eq!(dockerfile_steps(TRANSLATOR_DOCKERFILE), 19, "6 + 13 steps");
        assert_eq!(dockerfile_steps(WATCHER_DOCKERFILE), 6);
        let mut t = Tracker::new(Subject::Translator).with_steps(19);
        let mut at_models = None;
        for l in TRANSLATOR_BUILD.lines() {
            if t.feed(l)
                .is_some_and(|p| p.starts_with("Downloading translation files"))
                && at_models.is_none()
            {
                at_models = Some(t.per_mille());
            }
        }
        let at_models = at_models.expect("model downloads in the fixture");
        assert!((300..900).contains(&at_models), "{at_models}");
        // Without it, a later stage adds steps: the fraction holds instead of dropping.
        let mut t = Tracker::new(Subject::Translator);
        for l in [
            "#8 [deps 1/2] FROM x",
            "#8 DONE 1s",
            "#9 [deps 2/2] RUN y",
            "#9 DONE 1s",
        ] {
            t.feed(l);
        }
        assert_eq!(t.per_mille(), 1000);
        t.feed("#10 [stage-1 1/13] WORKDIR /app");
        assert_eq!(t.per_mille(), 1000);
    }

    #[test]
    fn the_phrases_say_what_happens_with_real_numbers() {
        let (lines, _) = phrases(Subject::Translator, TRANSLATOR_BUILD);
        let has = |prefix: &str| lines.iter().any(|l| l.starts_with(prefix));
        for expected in [
            "Preparing the translator",
            "Downloading the translator's base system: ",
            "Unpacking the translator's base system",
            "This step downloads about 285 MB.",
            "Downloading system packages: ",
            "Installing system packages: ",
            "Getting translation software: ",
            "Downloading translation software: ",
            "Installing translation software: ",
            "Downloading translation files: ",
            "Checking translation files: ",
            "Translation files checked: 20 files",
        ] {
            assert!(has(expected), "no {expected:?} in {lines:#?}");
        }
        assert!(lines.contains(&"Installing system packages: 331 of 331 set up".to_string()));
        assert!(
            !lines.iter().any(|l| l.contains(" 0 KB of 1 KB")),
            "tiny layers say nothing"
        );
        assert!(lines
            .iter()
            .any(|l| l == "Getting translation software: 1 package"));
        assert!(lines.contains(&"Downloading translation files: 1.5 GB of 1.5 GB".to_string()));
        let (reader, _) = phrases(Subject::Reader, READER_PULL);
        assert!(
            reader
                .iter()
                .any(|l| l.starts_with("Downloading the reader: ")),
            "{reader:#?}"
        );
    }

    #[test]
    fn nothing_raw_reaches_the_installer_lines() {
        for (subject, fixture) in [
            (Subject::Translator, TRANSLATOR_BUILD),
            (Subject::Watcher, WATCHER_BUILD),
            (Subject::Reader, READER_PULL),
        ] {
            let (lines, _) = phrases(subject, fixture);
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
                    "nvidia",
                    ".zip",
                    ".whl",
                ] {
                    assert!(!lower.contains(raw), "{l:?} contains {raw:?}");
                }
                assert!(
                    !l.split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|w| w.len() >= 12 && w.chars().all(|c| c.is_ascii_hexdigit())),
                    "{l:?} has an id"
                );
            }
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1.5G"), Some(1_610_612_736));
        assert_eq!(
            parse_size("581.2 MB".replace(' ', "").as_str()),
            Some(609_432_371)
        );
        assert_eq!(parse_size("4.63kB"), Some(4741));
        assert_eq!(parse_size("1184kB"), Some(1_212_416));
        assert_eq!(parse_size("12.3MiB"), Some(12_897_484));
        assert_eq!(parse_size("x"), None);
    }

    #[test]
    fn lines_are_paced_and_never_repeated() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut g = LineGate::new(t0);
        assert_eq!(
            g.offer("Preparing the translator".into(), at(0)).as_deref(),
            Some("Preparing the translator")
        );
        assert_eq!(
            g.offer("Preparing the translator".into(), at(10)),
            None,
            "duplicate"
        );
        // A new kind of line is written at once.
        assert!(g
            .offer("Installing system packages: 1 of 331".into(), at(20))
            .is_some());
        // Updates of the same kind: at most one a second, the newest kept.
        for n in 2..=50 {
            assert_eq!(
                g.offer(
                    format!("Installing system packages: {n} of 331"),
                    at(20 + n * 10)
                ),
                None
            );
        }
        assert_eq!(g.tick(at(600)), None, "not a second yet");
        assert_eq!(
            g.tick(at(1_020)).as_deref(),
            Some("Installing system packages: 50 of 331")
        );
        assert_eq!(g.tick(at(1_500)), None);
        assert!(g
            .offer("Installing system packages: 51 of 331".into(), at(2_100))
            .is_some());
    }

    #[test]
    fn a_silent_step_gets_a_heartbeat_with_the_real_elapsed_time() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut g = LineGate::new(t0);
        assert!(g
            .offer("Unpacking the translator's base system".into(), at(0))
            .is_some());
        assert_eq!(g.tick(at(9)), None);
        assert_eq!(
            g.tick(at(10)).as_deref(),
            Some("Still working on this step (10 s)")
        );
        assert_eq!(g.tick(at(15)), None);
        assert_eq!(
            g.tick(at(130)).as_deref(),
            Some("Still working on this step (2 min 10 s)")
        );
        // A new update of the same step keeps the step's start time.
        g.offer("Unpacking the translator's base system: x".into(), at(131));
        assert_eq!(
            g.tick(at(141)).as_deref(),
            Some("Still working on this step (2 min 21 s)")
        );
        assert_eq!(format_elapsed(Duration::from_secs(3_780)), "1 h 3 min");
    }
}
