//! Runtime smoke test against the Docker on this machine. Ignored by default:
//!   cargo test --test smoke -- --ignored --nocapture
//! Uses project `bd-test-backend`, writes only to a temp folder, starts no containers
//! except an optional, removed-afterwards GPU check when a translator image exists.

use std::collections::BTreeMap;
use std::time::Duration;

use biboo_lib::compose::{self, ComposeInput};
use biboo_lib::gpu;
use biboo_lib::runtime;
use biboo_lib::stack::Stack;

/// Needs a throwaway Suwayomi on BD_SUWAYOMI_PORT (default 4590), e.g.
/// `docker run -d --name bd-test-suwayomi -p 127.0.0.1:4590:4567 <pinned image>`.
#[tokio::test]
#[ignore]
async fn suwayomi_client_against_pinned_server() {
    let port: u16 = std::env::var("BD_SUWAYOMI_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(4590);
    let s = biboo_lib::suwayomi::Suwayomi::new(port);
    println!("suwayomi version: {:?}", s.version().await);
    let schema = s
        .introspect()
        .await
        .expect("schema has every field Biboo uses");
    let a = s.ensure_category("Auto Translate").await.unwrap();
    let b = s.ensure_category("Auto Translate").await.unwrap();
    assert_eq!(a, b, "ensure_category is idempotent");
    let lib = s.library(&schema).await.unwrap();
    println!("category id {a}; library has {} series", lib.len());
}

/// Needs a throwaway watcher on BD_WATCHER_PORT (default 4593).
#[tokio::test]
#[ignore]
async fn watcher_client_against_service() {
    let port: u16 = std::env::var("BD_WATCHER_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(4593);
    let w = biboo_lib::watcher::WatcherClient::new(port);
    let st = w.status().await.expect("status parses");
    println!("watcher status: {st:?}; health={}", w.health().await);
    w.pause().await.unwrap();
    assert_eq!(
        w.status().await.unwrap().state,
        biboo_lib::watcher::WatcherState::Paused
    );
    w.resume().await.unwrap();
    let e = w.retry("does-not-exist").await.unwrap_err();
    assert_eq!(e.code, biboo_lib::error::ErrorCode::NotFound);
    let e = w.skip("does-not-exist").await.unwrap_err();
    assert_eq!(e.code, biboo_lib::error::ErrorCode::NotFound);
}

#[tokio::test]
#[ignore]
async fn runtime_gpu_and_compose_config() {
    let noop = |_s: biboo_lib::types::RuntimeStatus| {};
    let d = runtime::detect("logs", false, &noop).await;
    println!(
        "runtime: kind={:?} state={:?}",
        d.status.kind, d.status.state
    );
    for c in &d.status.checks {
        println!("  check {}: {}", c.name, c.result);
    }
    let cli = d.cli.expect("a usable docker runtime");

    let smi = gpu::query_smi().await;
    println!("nvidia-smi: {smi:?}");
    let decision = gpu::decide(biboo_lib::settings::GpuSetting::Auto, &smi, None);
    println!("gpu decision (before docker check): {decision:?}");

    // Reuse a translator image built by the image developer, if there is one.
    let images = cli
        .run(
            [
                "image",
                "ls",
                "--format",
                "{{.Repository}}:{{.Tag}}",
                "--filter",
                "reference=biboo-desktop/translator",
            ],
            Duration::from_secs(30),
        )
        .await
        .map(|o| o.stdout)
        .unwrap_or_default();
    match images.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(img) => println!(
            "gpu check in docker ({img}): {:?}",
            gpu::verify_in_docker(cli, img).await
        ),
        None => println!("gpu check in docker: skipped (no biboo-desktop/translator image yet)"),
    }

    let dir = tempfile::tempdir().unwrap();
    let mk = |p: &str| {
        let d = dir.path().join(p);
        std::fs::create_dir_all(&d).unwrap();
        cli.host_path(&d)
    };
    let mut tags: BTreeMap<String, String> =
        compose::image_tags("0.0.0-smoke", biboo_lib::settings::ReaderChannel::Stable);
    tags.insert(
        "translator".into(),
        "bd-test-backend/translator:smoke".into(),
    );
    tags.insert("biboo".into(), "bd-test-backend/biboo:smoke".into());
    for gpu_on in [true, false] {
        let input = ComposeInput {
            project: "bd-test-backend".into(),
            images: tags.clone(),
            gpu: gpu_on,
            reader_port: 4791,
            translator_port: 8791,
            watcher_port: 4792,
            library_dir: mk("library"),
            reader: biboo_lib::compose::ReaderStack::Managed,
            config_dir: mk("config"),
            watcher_state_dir: mk("state"),
            translator_result_dir: mk("result"),
            translator_context: mk("ctx-translator"),
            biboo_context: mk("ctx-biboo"),
            translator_context_hash: "smoke".into(),
            biboo_context_hash: "smoke".into(),
            time_zone: "Etc/UTC".into(),
            app_version: "0.0.0-smoke".into(),
        };
        let file = dir.path().join(format!("compose-{gpu_on}.yaml"));
        std::fs::write(&file, compose::render(&input)).unwrap();
        let stack = Stack::new(cli, "bd-test-backend", &file);
        stack
            .config_check()
            .await
            .expect("docker compose config accepts the generated file");
        let rendered = stack
            .compose(&["config"], Duration::from_secs(60))
            .await
            .unwrap()
            .stdout;
        assert!(rendered.contains("host_ip: 127.0.0.1"));
        assert!(!rendered.contains("/app/models"));
        assert_eq!(rendered.contains("driver: nvidia"), gpu_on);
        println!(
            "compose config (gpu={gpu_on}): valid, {} lines",
            rendered.lines().count()
        );
    }
}
