//! Series rows and the queue/problem/recent summaries, built from the Suwayomi library,
//! translated chapters on disk and the watcher status. Pure functions, so they are tested
//! without a running stack.

use std::collections::{HashMap, HashSet};

use crate::suwayomi::{LibraryManga, LocalEntry};
use crate::types::ChapterInfo;
use crate::types::{
    cover_url, Problem, QueueNext, QueueSummary, RecentGroup, SeriesCounts, SeriesFilter,
    SeriesPage, SeriesRow, SeriesSort, SeriesStatus,
};
use crate::watcher::{SeriesRules, WChapter, WatcherState, WatcherStatus};

pub struct BuildInput<'a> {
    pub library: &'a [LibraryManga],
    /// series title -> (completed chapters, pages) from `library\local`.
    pub translated: &'a HashMap<String, (u32, u64)>,
    pub watcher: Option<&'a WatcherStatus>,
    pub rules: &'a SeriesRules,
    pub tag: &'a str,
}

fn iso(epoch: i64) -> String {
    chrono::DateTime::from_timestamp(epoch.max(0), 0)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn parse_iso(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.timestamp())
        .unwrap_or(0)
}

pub fn build_rows(input: &BuildInput) -> Vec<SeriesRow> {
    let w = input.watcher;
    let paused = w.is_some_and(|w| w.state == WatcherState::Paused);
    let mut waiting: HashMap<&str, u32> = HashMap::new();
    let mut failed: HashMap<&str, (u32, String)> = HashMap::new();
    let mut last_done: HashMap<&str, i64> = HashMap::new();
    if let Some(w) = w {
        for q in &w.queue {
            *waiting.entry(q.series.as_str()).or_default() += 1;
        }
        for f in &w.failures {
            if f.is_problem() {
                let e = failed.entry(f.series.as_str()).or_insert((0, f.id.clone()));
                e.0 += 1;
            } else {
                // Automatic retry still pending: it is waiting, not a problem yet.
                *waiting.entry(f.series.as_str()).or_default() += 1;
            }
        }
        for r in &w.recent {
            let t = parse_iso(&r.finished_at);
            let e = last_done.entry(r.series.as_str()).or_default();
            *e = (*e).max(t);
        }
    }
    input
        .library
        .iter()
        .map(|m| {
            let current = w
                .and_then(|w| w.current.as_ref())
                .filter(|c| c.series == m.title);
            let status = if let Some(c) = current {
                if paused {
                    SeriesStatus::Paused {
                        chapter: c.chapter.clone(),
                    }
                } else {
                    SeriesStatus::Translating {
                        chapter: c.chapter.clone(),
                    }
                }
            } else if let Some((n, id)) = failed.get(m.title.as_str()) {
                SeriesStatus::Problem {
                    failed_chapters: *n,
                    problem_id: id.clone(),
                }
            } else if let Some(n) = waiting.get(m.title.as_str()) {
                SeriesStatus::Waiting { chapters: *n }
            } else {
                SeriesStatus::None
            };
            let translated = input.translated.get(&m.title).map(|t| t.0).unwrap_or(0);
            let updated = m
                .updated_at
                .max(last_done.get(m.title.as_str()).copied().unwrap_or(0));
            SeriesRow {
                id: m.id,
                title: m.title.clone(),
                cover_url: Some(cover_url(m.id)),
                chapters_downloaded: m.download_count.max(translated),
                chapters_translated: translated,
                enabled: input
                    .rules
                    .should_translate(&m.title, &m.categories, input.tag),
                status,
                updated_at: iso(updated),
            }
        })
        .collect()
}

pub fn matches_filter(row: &SeriesRow, filter: SeriesFilter) -> bool {
    match filter {
        SeriesFilter::All => true,
        SeriesFilter::Translating => matches!(
            row.status,
            SeriesStatus::Translating { .. } | SeriesStatus::Paused { .. }
        ),
        SeriesFilter::Waiting => matches!(row.status, SeriesStatus::Waiting { .. }),
        SeriesFilter::Off => !row.enabled,
        SeriesFilter::Problems => matches!(row.status, SeriesStatus::Problem { .. }),
    }
}

pub fn matches_search(row: &SeriesRow, search: Option<&str>) -> bool {
    match search.map(str::trim).filter(|s| !s.is_empty()) {
        None => true,
        Some(s) => row.title.to_lowercase().contains(&s.to_lowercase()),
    }
}

pub fn counts(rows: &[SeriesRow]) -> SeriesCounts {
    let c = |f| rows.iter().filter(|r| matches_filter(r, f)).count() as u32;
    SeriesCounts {
        all: c(SeriesFilter::All),
        translating: c(SeriesFilter::Translating),
        waiting: c(SeriesFilter::Waiting),
        off: c(SeriesFilter::Off),
        problems: c(SeriesFilter::Problems),
    }
}

fn waiting_weight(row: &SeriesRow) -> u32 {
    match row.status {
        SeriesStatus::Waiting { chapters } => chapters,
        SeriesStatus::Translating { .. } | SeriesStatus::Paused { .. } => 1,
        _ => 0,
    }
}

pub const MAX_PAGE: usize = 500;

pub fn list(
    rows: &[SeriesRow],
    search: Option<&str>,
    filter: SeriesFilter,
    sort: SeriesSort,
    offset: usize,
    limit: usize,
) -> SeriesPage {
    let mut hits: Vec<&SeriesRow> = rows
        .iter()
        .filter(|r| matches_filter(r, filter) && matches_search(r, search))
        .collect();
    let by_name = |a: &&SeriesRow, b: &&SeriesRow| {
        a.title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then(a.id.cmp(&b.id))
    };
    match sort {
        SeriesSort::Name => hits.sort_by(by_name),
        SeriesSort::RecentlyUpdated => {
            hits.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| by_name(a, b)))
        }
        SeriesSort::MostWaiting => hits.sort_by(|a, b| {
            waiting_weight(b)
                .cmp(&waiting_weight(a))
                .then_with(|| by_name(a, b))
        }),
    }
    let total = hits.len() as u32;
    let items = hits
        .into_iter()
        .skip(offset)
        .take(limit.min(MAX_PAGE))
        .cloned()
        .collect();
    SeriesPage {
        total,
        counts: counts(rows),
        items,
    }
}

/// Ids of rows matching search + filter (for "select all N results").
pub fn matching_ids(rows: &[SeriesRow], search: Option<&str>, filter: SeriesFilter) -> Vec<i64> {
    rows.iter()
        .filter(|r| matches_filter(r, filter) && matches_search(r, search))
        .map(|r| r.id)
        .collect()
}

/// Ids whose row changed between two builds (added, removed or different).
pub fn changed_ids(old: &[SeriesRow], new: &[SeriesRow]) -> Vec<i64> {
    let old_map: HashMap<i64, &SeriesRow> = old.iter().map(|r| (r.id, r)).collect();
    let new_ids: HashSet<i64> = new.iter().map(|r| r.id).collect();
    let mut ids: Vec<i64> = new
        .iter()
        .filter(|r| old_map.get(&r.id) != Some(r))
        .map(|r| r.id)
        .collect();
    ids.extend(
        old.iter()
            .filter(|r| !new_ids.contains(&r.id))
            .map(|r| r.id),
    );
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The manga to open in the reader for a series row: its translated copy on the Local
/// source when it has translated chapters and that copy is found, otherwise the original.
/// Returns `(manga id, is translated copy)`.
pub fn reader_manga_id(
    series_id: i64,
    title: &str,
    chapters_translated: u32,
    local: &[LocalEntry],
) -> (i64, bool) {
    if chapters_translated == 0 {
        return (series_id, false);
    }
    // The watcher names the folder after the series title (ComicInfo `Series`).
    let exact = local.iter().find(|e| e.url == title || e.title == title);
    let found = exact.or_else(|| {
        let t = title.to_lowercase();
        local
            .iter()
            .find(|e| e.url.to_lowercase() == t || e.title.to_lowercase() == t)
    });
    match found {
        Some(e) => (e.id, true),
        None => (series_id, false),
    }
}

/// Downloaded chapters (watcher) in Suwayomi's chapter-number order, matched on the
/// chapter name; names Suwayomi doesn't know are ordered by the number in the name, then
/// last.
pub fn order_chapters(watcher: Vec<WChapter>, numbers: &HashMap<String, f64>) -> Vec<ChapterInfo> {
    let from_name = |n: &str| {
        n.split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .map(|s| s.trim_matches('.'))
            .find_map(|s| s.parse::<f64>().ok())
    };
    let mut out: Vec<ChapterInfo> = watcher
        .into_iter()
        .map(|c| ChapterInfo {
            number: numbers
                .get(&c.chapter)
                .copied()
                .or_else(|| from_name(&c.chapter))
                .unwrap_or(f64::MAX),
            id: c.id,
            name: c.chapter,
            translated: c.translated,
        })
        .collect();
    out.sort_by(|a, b| {
        a.number
            .partial_cmp(&b.number)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

pub fn title_to_id(library: &[LibraryManga]) -> HashMap<String, i64> {
    library.iter().map(|m| (m.title.clone(), m.id)).collect()
}

pub fn queue_summary(w: &WatcherStatus, ids: &HashMap<String, i64>) -> QueueSummary {
    let distinct: HashSet<&str> = w.queue.iter().map(|q| q.series.as_str()).collect();
    let mut next: Vec<QueueNext> = Vec::new();
    for q in &w.queue {
        if next.iter().any(|n| n.series == q.series) {
            continue;
        }
        if next.len() == 3 {
            break;
        }
        let in_series = w.queue.iter().filter(|x| x.series == q.series).count() as u32;
        let id = ids.get(&q.series).copied().unwrap_or(0);
        next.push(QueueNext {
            series_id: id,
            series: q.series.clone(),
            chapter: q.chapter.clone(),
            more_in_series: in_series.saturating_sub(1),
            cover_url: (id != 0).then(|| cover_url(id)),
        });
    }
    QueueSummary {
        chapters: w.queue.len() as u32,
        series: distinct.len() as u32,
        next,
    }
}

pub fn problems(w: &WatcherStatus, ids: &HashMap<String, i64>) -> Vec<Problem> {
    w.failures
        .iter()
        .filter(|f| f.is_problem())
        .map(|f| {
            let id = ids.get(&f.series).copied().unwrap_or(0);
            Problem {
                id: f.id.clone(),
                series_id: id,
                series: f.series.clone(),
                chapter: f.chapter.clone(),
                message: format!("{} couldn't be translated", f.chapter),
                detail: plain_failure(f.attempts, &f.error),
                attempts: f.attempts,
                last_attempt_at: f.last_attempt_at.clone(),
                cover_url: (id != 0).then(|| cover_url(id)),
                fix_in_settings: false,
            }
        })
        .collect()
}

fn plain_failure(attempts: u32, error: &str) -> String {
    let reason = if error.contains("BlankPage") || error.contains("1x1") {
        "The translator returned empty pages."
    } else if error.contains("TypeError")
        || error.contains("ConnectionRefused")
        || error.contains("fetch")
    {
        "The translator wasn't reachable."
    } else if error.contains("Translation API error") {
        "The translator couldn't handle a page."
    } else {
        "A page couldn't be read."
    };
    let times = if attempts == 1 {
        "once".to_string()
    } else {
        format!("{attempts} times")
    };
    format!("Tried {times}. {reason}")
}

/// "Chapter 48", "Chapters 10–12", or "3 chapters" when titles are not plain numbers.
pub fn chapters_label(titles: &[String]) -> String {
    if titles.len() == 1 {
        return titles[0].clone();
    }
    let nums: Option<Vec<f64>> = titles
        .iter()
        .map(|t| {
            let rest = t
                .trim()
                .strip_prefix("Chapter ")
                .or_else(|| t.trim().strip_prefix("Ch. "))?;
            rest.trim().parse::<f64>().ok()
        })
        .collect();
    match nums {
        Some(mut n) if !n.is_empty() => {
            n.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let fmt = |x: f64| {
                if x.fract() == 0.0 {
                    format!("{}", x as i64)
                } else {
                    format!("{x}")
                }
            };
            format!("Chapters {}\u{2013}{}", fmt(n[0]), fmt(n[n.len() - 1]))
        }
        _ => format!("{} chapters", titles.len()),
    }
}

/// Recent chapters grouped by consecutive series, newest first, at most 5 groups.
pub fn recent_groups(w: &WatcherStatus, ids: &HashMap<String, i64>) -> Vec<RecentGroup> {
    let mut groups: Vec<(String, Vec<String>, Vec<String>, String)> = Vec::new();
    for r in &w.recent {
        match groups.last_mut() {
            Some(g) if g.0 == r.series => {
                g.1.push(r.chapter.clone());
                g.2.push(r.id.clone());
                if r.finished_at > g.3 {
                    g.3 = r.finished_at.clone();
                }
            }
            _ => {
                if groups.len() == 5 {
                    break;
                }
                groups.push((
                    r.series.clone(),
                    vec![r.chapter.clone()],
                    vec![r.id.clone()],
                    r.finished_at.clone(),
                ));
            }
        }
    }
    groups
        .into_iter()
        .map(|(series, chapters, chapter_ids, finished_at)| RecentGroup {
            series_id: ids.get(&series).copied().unwrap_or(0),
            chapters: chapters_label(&chapters),
            series,
            chapter_ids,
            finished_at,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watcher::{WCurrent, WFailure, WQueueItem, WRecent};

    fn manga(id: i64, title: &str, updated: i64, downloads: u32) -> LibraryManga {
        LibraryManga {
            id,
            title: title.into(),
            thumbnail_url: None,
            download_count: downloads,
            categories: vec![],
            updated_at: updated,
        }
    }

    fn status() -> WatcherStatus {
        WatcherStatus {
            state: WatcherState::Translating,
            current: Some(WCurrent {
                id: "c1".into(),
                series: "Spy x Family".into(),
                chapter: "Chapter 12".into(),
                page: 4,
                pages: 30,
                started_at: "2026-12-14T10:00:00.000Z".into(),
            }),
            queue: vec![
                WQueueItem {
                    id: "q1".into(),
                    series: "Spy x Family".into(),
                    chapter: "Chapter 13".into(),
                    pages: 20,
                },
                WQueueItem {
                    id: "q2".into(),
                    series: "Slime".into(),
                    chapter: "Chapter 1".into(),
                    pages: 20,
                },
                WQueueItem {
                    id: "q3".into(),
                    series: "Slime".into(),
                    chapter: "Chapter 2".into(),
                    pages: 20,
                },
                WQueueItem {
                    id: "q4".into(),
                    series: "Slime".into(),
                    chapter: "Chapter 3".into(),
                    pages: 20,
                },
                WQueueItem {
                    id: "q5".into(),
                    series: "Nige".into(),
                    chapter: "Chapter 9".into(),
                    pages: 20,
                },
                WQueueItem {
                    id: "q6".into(),
                    series: "Isekai".into(),
                    chapter: "Chapter 2".into(),
                    pages: 20,
                },
            ],
            failures: vec![
                WFailure {
                    id: "f1".into(),
                    series: "86".into(),
                    chapter: "Chapter 3".into(),
                    error: "BlankPageError: 1x1".into(),
                    attempts: 3,
                    last_attempt_at: "2026-12-14T09:40:00.000Z".into(),
                    next_retry_at: None,
                },
                WFailure {
                    id: "f2".into(),
                    series: "Frieren".into(),
                    chapter: "Chapter 5".into(),
                    error: "x".into(),
                    attempts: 1,
                    last_attempt_at: "2026-12-14T09:40:00.000Z".into(),
                    next_retry_at: Some("2026-12-14T09:41:00.000Z".into()),
                },
            ],
            recent: vec![
                WRecent {
                    id: "r1".into(),
                    series: "Spy x Family".into(),
                    chapter: "Chapter 11".into(),
                    pages: 19,
                    finished_at: "2026-12-14T09:58:00.000Z".into(),
                    seconds_per_page: 3.0,
                },
                WRecent {
                    id: "r2".into(),
                    series: "Spy x Family".into(),
                    chapter: "Chapter 10".into(),
                    pages: 19,
                    finished_at: "2026-12-14T09:50:00.000Z".into(),
                    seconds_per_page: 3.0,
                },
                WRecent {
                    id: "r3".into(),
                    series: "Slime".into(),
                    chapter: "Extra: Bonus".into(),
                    pages: 19,
                    finished_at: "2026-12-14T09:40:00.000Z".into(),
                    seconds_per_page: 3.0,
                },
            ],
            translator_reachable: true,
        }
    }

    fn rows() -> Vec<SeriesRow> {
        let lib = vec![
            manga(1, "Spy x Family", 100, 12),
            manga(2, "Slime", 300, 3),
            manga(3, "86", 200, 5),
            manga(4, "Frieren", 50, 5),
            manga(5, "Apothecary", 400, 2),
            manga(6, "spy kids", 10, 1),
        ];
        let mut translated = HashMap::new();
        translated.insert("Spy x Family".to_string(), (11u32, 300u64));
        let mut rules = SeriesRules::default();
        rules.set_enabled("Apothecary", false);
        let w = status();
        build_rows(&BuildInput {
            library: &lib,
            translated: &translated,
            watcher: Some(&w),
            rules: &rules,
            tag: "Auto Translate",
        })
    }

    #[test]
    fn statuses_and_counts() {
        let r = rows();
        let by = |id| r.iter().find(|x| x.id == id).unwrap();
        assert_eq!(
            by(1).status,
            SeriesStatus::Translating {
                chapter: "Chapter 12".into()
            }
        );
        assert_eq!(by(1).chapters_translated, 11);
        assert_eq!(by(2).status, SeriesStatus::Waiting { chapters: 3 });
        assert_eq!(
            by(3).status,
            SeriesStatus::Problem {
                failed_chapters: 1,
                problem_id: "f1".into()
            }
        );
        assert_eq!(
            by(4).status,
            SeriesStatus::Waiting { chapters: 1 },
            "pending retry is waiting"
        );
        assert!(!by(5).enabled);
        assert_eq!(by(6).status, SeriesStatus::None);
        assert_eq!(
            counts(&r),
            SeriesCounts {
                all: 6,
                translating: 1,
                waiting: 2,
                off: 1,
                problems: 1
            }
        );
    }

    #[test]
    fn search_is_case_insensitive_substring_and_counts_ignore_it() {
        let r = rows();
        let p = list(&r, Some("SPY"), SeriesFilter::All, SeriesSort::Name, 0, 50);
        assert_eq!(p.total, 2);
        assert_eq!(p.items[0].title, "spy kids");
        assert_eq!(p.items[1].title, "Spy x Family");
        assert_eq!(p.counts.all, 6);
        let p = list(&r, Some("  "), SeriesFilter::All, SeriesSort::Name, 0, 50);
        assert_eq!(p.total, 6);
    }

    #[test]
    fn sorting_and_paging() {
        let r = rows();
        let p = list(
            &r,
            None,
            SeriesFilter::All,
            SeriesSort::RecentlyUpdated,
            0,
            2,
        );
        assert_eq!(p.total, 6);
        // Recently translated chapters count as updates.
        assert_eq!(p.items.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1, 2]);
        let p = list(
            &r,
            None,
            SeriesFilter::All,
            SeriesSort::RecentlyUpdated,
            2,
            2,
        );
        assert_eq!(p.items.iter().map(|x| x.id).collect::<Vec<_>>(), vec![5, 3]);
        let p = list(&r, None, SeriesFilter::All, SeriesSort::MostWaiting, 0, 3);
        assert_eq!(p.items[0].id, 2);
        let p = list(&r, None, SeriesFilter::All, SeriesSort::Name, 10, 5);
        assert!(p.items.is_empty());
        let p = list(&r, None, SeriesFilter::Off, SeriesSort::Name, 0, 5);
        assert_eq!(p.items.len(), 1);
        assert_eq!(matching_ids(&r, Some("spy"), SeriesFilter::All), vec![1, 6]);
    }

    #[test]
    fn changed_ids_detects_edits_and_removals() {
        let a = rows();
        let mut b = a.clone();
        b[1].enabled = false;
        b.pop();
        assert_eq!(changed_ids(&a, &b), vec![2, 6]);
    }

    #[test]
    fn reader_target_prefers_the_translated_local_copy() {
        // Shape of `mangas(condition:{sourceId:"0"}) { nodes { id title url } }` on v2.4.2512.
        let local = crate::suwayomi::parse_local_entries(&serde_json::json!({
            "mangas": { "nodes": [
                { "id": 1084, "title": "Chainsaw Man", "url": "Chainsaw Man" },
                { "id": 1081, "title": "[Pixiv | Twitter] ゼツレッド (2587756 | @zetu_purpur)",
                  "url": "[Pixiv | Twitter] ゼツレッド (2587756 | @zetu_purpur)" },
                { "id": 1046, "title": "Tensei Shitara Slime Datta Ken", "url": "Tensei Shitara Slime Datta Ken" }
            ] }
        }));
        assert_eq!(local.len(), 3);
        assert_eq!(reader_manga_id(4, "Chainsaw Man", 1, &local), (1084, true));
        assert_eq!(
            reader_manga_id(
                851,
                "[Pixiv | Twitter] ゼツレッド (2587756 | @zetu_purpur)",
                1,
                &local
            ),
            (1081, true)
        );
        // Case differs between the library title and the folder Biboo wrote.
        assert_eq!(
            reader_manga_id(43, "Tensei shitara slime datta ken", 5, &local),
            (1046, true)
        );
        // Not translated yet, or no local entry: the original series.
        assert_eq!(reader_manga_id(4, "Chainsaw Man", 0, &local), (4, false));
        assert_eq!(reader_manga_id(7, "Spy x Family", 5, &local), (7, false));
    }

    #[test]
    fn chapters_follow_suwayomi_numbers() {
        // `GET /chapters` (watcher, folder order) and Suwayomi's chapterNumber per name.
        let w: Vec<WChapter> = serde_json::from_str(
            r#"[{"id":"c10","chapter":"Chapter 10","pages":20,"translated":false},
                {"id":"c2","chapter":"Chapter 2","pages":19,"translated":true},
                {"id":"x","chapter":"Extra: Bonus","pages":4,"translated":false},
                {"id":"c8.5","chapter":"Chapter 8.5","pages":12,"translated":false},
                {"id":"v1","chapter":"Vol.1 Ch.3 Side","pages":8,"translated":true}]"#,
        )
        .unwrap();
        let mut numbers = HashMap::new();
        numbers.insert("Chapter 10".to_string(), 10.0);
        numbers.insert("Chapter 2".to_string(), 2.0);
        numbers.insert("Chapter 8.5".to_string(), 8.5);
        numbers.insert("Extra: Bonus".to_string(), 9.0);
        let out = order_chapters(w, &numbers);
        let ids: Vec<&str> = out.iter().map(|c| c.id.as_str()).collect();
        // "Vol.1 Ch.3 Side" is unknown to Suwayomi: ordered by the first number in its name.
        assert_eq!(ids, ["v1", "c2", "c8.5", "x", "c10"]);
        assert_eq!(out[1].name, "Chapter 2");
        assert!(out[1].translated);
        assert_eq!(out[2].number, 8.5);
    }

    #[test]
    fn summaries() {
        let w = status();
        let ids = title_to_id(&[manga(1, "Spy x Family", 0, 0), manga(2, "Slime", 0, 0)]);
        let q = queue_summary(&w, &ids);
        assert_eq!(q.chapters, 6);
        assert_eq!(q.series, 4);
        assert_eq!(q.next.len(), 3);
        assert_eq!(q.next[1].series, "Slime");
        assert_eq!(q.next[1].more_in_series, 2);
        assert!(q.next[2].cover_url.is_none(), "unknown series has no cover");

        let p = problems(&w, &ids);
        assert_eq!(p.len(), 1);
        assert_eq!(
            p[0].detail,
            "Tried 3 times. The translator returned empty pages."
        );

        let r = recent_groups(&w, &ids);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].chapters, "Chapters 10\u{2013}11");
        assert_eq!(r[0].chapter_ids, vec!["r1", "r2"]);
        assert_eq!(r[1].chapters, "Extra: Bonus");
        assert_eq!(
            chapters_label(&["Vol.1".into(), "Vol.2".into()]),
            "2 chapters"
        );
    }
}
