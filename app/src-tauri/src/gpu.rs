//! GPU detection: `nvidia-smi` for the card and driver, then one check inside Docker that
//! torch in the translator image can see it. The CUDA 13 image needs driver R580+.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::process::{self, CmdError, CmdOutput};
use crate::runtime::DockerCli;
use crate::settings::GpuSetting;
use crate::types::{GpuMode, GpuStatus};

pub const MIN_DRIVER_MAJOR: u32 = 580;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmiCard {
    pub name: String,
    pub driver_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmiResult {
    Card(SmiCard),
    /// No NVIDIA tooling or driver on this PC.
    NoNvidia(String),
}

pub fn parse_nvidia_smi(result: &Result<CmdOutput, CmdError>) -> SmiResult {
    let out = match result {
        Err(CmdError::NotFound) => return SmiResult::NoNvidia("nvidia-smi not found".into()),
        Err(e) => return SmiResult::NoNvidia(format!("nvidia-smi: {e}")),
        Ok(o) => o,
    };
    if !out.success() {
        return SmiResult::NoNvidia(out.combined());
    }
    for line in out.stdout.lines() {
        let mut parts = line.split(',').map(str::trim);
        let (Some(name), Some(driver)) = (parts.next(), parts.next()) else {
            continue;
        };
        if name.is_empty() || !driver.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        return SmiResult::Card(SmiCard {
            name: name.to_string(),
            driver_version: driver.to_string(),
        });
    }
    SmiResult::NoNvidia(format!("unexpected nvidia-smi output: {}", out.combined()))
}

pub fn driver_major(version: &str) -> Option<u32> {
    version.split('.').next()?.trim().parse().ok()
}

pub async fn query_smi() -> SmiResult {
    let r = process::run(
        "nvidia-smi",
        ["--query-gpu=name,driver_version", "--format=csv,noheader"],
        Duration::from_secs(20),
    )
    .await;
    parse_nvidia_smi(&r)
}

/// The check the translator image itself runs at start: real CUDA operations, because
/// `torch.cuda.is_available()` is also true for cards the image has no kernels for
/// (e.g. GTX 10xx). Passed with `python -c`, so it works on any build of the image.
const CUDA_PROBE: &str = include_str!("../../../images/translator/cuda_probe.py");
const PROBE_OK: &str = "BIBOO_CUDA_OK";
const PROBE_FAIL: &str = "BIBOO_CUDA_FAIL";

/// Reads the probe's result line. `Ok(false)` carries no reason; it is logged here.
pub fn parse_cuda_probe(out: &CmdOutput) -> Result<bool, String> {
    for line in out.stdout.lines().map(str::trim) {
        if let Some(device) = line.strip_prefix(PROBE_OK) {
            tracing::info!(target: "setup", device = device.trim(), "CUDA works inside Docker");
            return Ok(true);
        }
        if let Some(reason) = line.strip_prefix(PROBE_FAIL) {
            tracing::warn!(target: "setup", reason = reason.trim(), "CUDA does not work inside Docker; using the processor");
            return Ok(false);
        }
    }
    // No result line: docker could not start the container, or python crashed.
    Err(format!("exit code {:?}: {}", out.code, out.combined()))
}

/// Runs the CUDA probe inside the translator image with all GPUs attached. True when
/// CUDA operations really work there.
pub async fn verify_in_docker(cli: DockerCli, image: &str) -> Result<bool, String> {
    let r = cli
        .run(
            [
                "run",
                "--rm",
                "--gpus",
                "all",
                "--entrypoint",
                "python",
                image,
                "-c",
                CUDA_PROBE,
            ],
            Duration::from_secs(300),
        )
        .await;
    match r {
        Ok(o) => parse_cuda_probe(&o),
        Err(e) => Err(e.to_string()),
    }
}

/// Cached result of the in-Docker check, keyed by image and driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuVerification {
    pub image: String,
    pub driver_version: String,
    pub cuda_available: bool,
}

pub const REASON_OLD_DRIVER: &str = "Update your NVIDIA driver to translate faster.";
pub const REASON_NOT_VISIBLE: &str =
    "Your graphics card isn't available to the translator right now, so translation is slower.";
pub const REASON_FORCED_NO_CARD: &str =
    "No NVIDIA graphics card was found, so translation runs on the processor.";

/// Picks GPU or CPU. `verified` is the in-Docker check for this card (None = not run yet;
/// it is optimistic so the first build can use GPU mode, then corrected).
pub fn decide(setting: GpuSetting, smi: &SmiResult, verified: Option<bool>) -> GpuStatus {
    let card = match smi {
        SmiResult::Card(c) => c,
        SmiResult::NoNvidia(_) => {
            return GpuStatus {
                reason_cpu: (setting == GpuSetting::Always).then(|| REASON_FORCED_NO_CARD.into()),
                ..GpuStatus::cpu()
            }
        }
    };
    let base = GpuStatus {
        mode: GpuMode::Cpu,
        name: Some(card.name.clone()),
        driver_version: Some(card.driver_version.clone()),
        reason_cpu: None,
    };
    if setting == GpuSetting::Never {
        return base;
    }
    let driver_ok = driver_major(&card.driver_version).is_some_and(|m| m >= MIN_DRIVER_MAJOR);
    if !driver_ok {
        return GpuStatus {
            reason_cpu: Some(REASON_OLD_DRIVER.into()),
            ..base
        };
    }
    if verified == Some(false) {
        return GpuStatus {
            reason_cpu: Some(REASON_NOT_VISIBLE.into()),
            ..base
        };
    }
    GpuStatus {
        mode: GpuMode::Gpu,
        ..base
    }
}

/// One-line description for the setup step.
pub fn step_detail(status: &GpuStatus) -> String {
    match (status.mode, &status.name) {
        (GpuMode::Gpu, Some(name)) => name.clone(),
        (GpuMode::Cpu, Some(name)) => format!("{name} (using the processor)"),
        _ => "No compatible graphics card, using the processor".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(stdout: &str) -> Result<CmdOutput, CmdError> {
        Ok(CmdOutput {
            code: Some(0),
            stdout: stdout.into(),
            stderr: String::new(),
        })
    }

    #[test]
    fn parses_real_output() {
        // Captured on this machine.
        let r = parse_nvidia_smi(&ok("NVIDIA GeForce RTX 5050, 621.40\r\n"));
        assert_eq!(
            r,
            SmiResult::Card(SmiCard {
                name: "NVIDIA GeForce RTX 5050".into(),
                driver_version: "621.40".into()
            })
        );
        assert_eq!(driver_major("621.40"), Some(621));
    }

    #[test]
    fn not_found_and_driver_failure() {
        assert!(matches!(
            parse_nvidia_smi(&Err(CmdError::NotFound)),
            SmiResult::NoNvidia(_)
        ));
        let failed = Ok(CmdOutput {
            code: Some(9),
            stdout: "NVIDIA-SMI has failed because it couldn't communicate with the NVIDIA driver. Make sure that the latest NVIDIA driver is installed and running.".into(),
            stderr: String::new(),
        });
        assert!(matches!(parse_nvidia_smi(&failed), SmiResult::NoNvidia(_)));
        assert!(matches!(
            parse_nvidia_smi(&ok("No devices were found\n")),
            SmiResult::NoNvidia(_)
        ));
    }

    #[test]
    fn a_visible_card_that_cannot_run_cuda_is_not_verified() {
        // What an unsupported card produces: torch says "available", the first operation fails.
        let unsupported = ok("True\nBIBOO_CUDA_FAIL NVIDIA GeForce GTX 1060 | sm_61: a CUDA operation failed (RuntimeError: CUDA error: no kernel image is available for execution on the device); this build supports sm_75,sm_80,sm_86,sm_90,sm_100,sm_120\n");
        assert_eq!(parse_cuda_probe(&unsupported.unwrap()), Ok(false));
        assert_eq!(
            parse_cuda_probe(&ok("BIBOO_CUDA_OK NVIDIA GeForce RTX 5050 | sm_120\r\n").unwrap()),
            Ok(true)
        );
        // is_available() alone proves nothing.
        assert!(parse_cuda_probe(&ok("True\n").unwrap()).is_err());
        // Crash or docker error: no verdict, the caller falls back to the processor.
        let crashed = CmdOutput {
            code: Some(139),
            stdout: String::new(),
            stderr: "Segmentation fault".into(),
        };
        assert!(parse_cuda_probe(&crashed).is_err());
        // The probe sent to the image really computes on the GPU and reports in this format.
        for needle in [PROBE_OK, PROBE_FAIL, "device=\"cuda\"", ".item()", "conv2d"] {
            assert!(CUDA_PROBE.contains(needle), "probe lacks {needle}");
        }
    }

    #[test]
    fn decisions() {
        let card = |d: &str| {
            SmiResult::Card(SmiCard {
                name: "NVIDIA GeForce RTX 5050".into(),
                driver_version: d.into(),
            })
        };
        assert_eq!(
            decide(GpuSetting::Auto, &card("621.40"), None).mode,
            GpuMode::Gpu
        );
        assert_eq!(
            decide(GpuSetting::Auto, &card("621.40"), Some(true)).mode,
            GpuMode::Gpu
        );
        let old = decide(GpuSetting::Auto, &card("566.36"), None);
        assert_eq!(old.mode, GpuMode::Cpu);
        assert_eq!(old.reason_cpu.as_deref(), Some(REASON_OLD_DRIVER));
        let hidden = decide(GpuSetting::Auto, &card("621.40"), Some(false));
        assert_eq!(hidden.reason_cpu.as_deref(), Some(REASON_NOT_VISIBLE));
        let never = decide(GpuSetting::Never, &card("621.40"), Some(true));
        assert_eq!(never.mode, GpuMode::Cpu);
        assert!(never.reason_cpu.is_none());
        let none = decide(GpuSetting::Auto, &SmiResult::NoNvidia("x".into()), None);
        assert_eq!(none, GpuStatus::cpu());
    }
}
