//! Metadata-only startup snapshot. Never construct a Session: its Drop reclaims media.
use super::{Budget, Buffers, Config, FixedBuffers, Session, StoragePlan, Store, setting};
use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io, os::fd::AsRawFd, path::Path};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pass,
    Unchecked,
    Warn,
    Fail,
}
use Status::*;

#[derive(Serialize)]
struct Check {
    status: Status,
    evidence: Value,
    action: &'static str,
}

#[derive(Default, Serialize)]
#[serde(transparent)]
struct Checks(BTreeMap<&'static str, Check>);

impl Checks {
    fn add(&mut self, name: &'static str, status: Status, evidence: Value, action: &'static str) {
        self.0.insert(
            name,
            Check {
                status,
                evidence,
                action: if status == Pass { "" } else { action },
            },
        );
    }

    fn status(&self) -> Status {
        self.0
            .values()
            .map(|check| check.status)
            .max()
            .unwrap_or(Unchecked)
    }

    fn report(&self, session: &Path, root: &Path, mut output: impl io::Write) -> Result<()> {
        let status = self.status();
        let report = json!({"session":session, "root":root, "status":status, "checks":self});
        writeln!(output, "{report}")?;
        ensure!(status != Fail, "doctor found startup blockers");
        Ok(())
    }

    fn storage(&mut self, layout: &StoragePlan, available: Result<u64>) {
        let deficit = layout.file_shortfall();
        self.add("file_size", if deficit == 0 { Pass } else { Fail },
            json!({"recording_bytes":layout.recording_bytes, "file_size_soft_bytes":layout.file_size_soft_bytes,
                   "file_size_shortfall_bytes":deficit}),
            "Check ulimit -f in the recorder shell or reduce REPLAY_FRAMES.");
        match available {
            Ok(bytes) => {
                let disk = layout.disk(bytes);
                self.add("recording_space", if disk.shortfall_bytes == 0 { Pass } else { Fail },
                    json!(disk), "Free space on the recording filesystem or choose REPLAY_FRAMES within frame_range.");
            }
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                self.add("recording_space", Unchecked, json!(format!("{e:#}")),
                    "Run can create a missing root. Verify the intended mount and rerun doctor with an existing directory.");
            }
            Err(e) => self.add(
                "recording_space",
                Fail,
                json!(format!("{e:#}")),
                "Use an accessible recording directory on a writable filesystem, not a symlink.",
            ),
        }
    }

    fn buffers(&mut self, budget: Result<FixedBuffers>) {
        match budget {
            Ok(pool) => self.add("fixed_buffers", if pool.memlock_shortfall_bytes == 0 { Pass } else { Warn },
                json!(pool), "Check ulimit -l (KiB) in the recorder shell against pool_bytes. Registration depends on privileges and pinned pages."),
            Err(e) => self.add("fixed_buffers", Fail, json!(format!("{e:#}")), "Check the configured buffer count."),
        }
    }

    fn inputs(&mut self, config: &Config) {
        let cameras = 1 + usize::from(config.dual);
        self.add(
            "options",
            Pass,
            json!({"cameras":cameras, "delay":config.delay, "capture_lag":config.lag}),
            "",
        );
        if let Some(domain) = &config.external {
            self.add("external_inputs", Unchecked,
                json!({"domain":domain.to_string_lossy(), "input_flows":&config.flows[..cameras], "minimum_history":config.lag-config.offset+replay_mxl::HISTORY_OVERHEAD,"publication_offset":config.offset}),
                "Check A/B in argument order with replay inputs DOMAIN FLOW_A [FLOW_B] [--offset TICKS] --lag TICKS. Flow presence, format and history require readers.");
        }
    }

    fn configuration(&mut self, config: &Config, root: &Path) {
        self.inputs(config);
        let cameras = 1 + usize::from(config.dual);
        self.buffers(
            Buffers::configured(config.delay).and_then(|n| FixedBuffers::current(cameras, n)),
        );
        match StoragePlan::configured(cameras, config.delay, config.offset) {
            Ok(layout) => {
                self.add(
                    "layout",
                    Pass,
                    json!({"layout":layout, "timing":layout.timing(config.lag,config.offset)}),
                    "",
                );
                self.storage(&layout, Store::available_bytes(root));
            }
            Err(e) => {
                self.add(
                    "layout",
                    Fail,
                    json!(format!("{e:#}")),
                    "Check delay, REPLAY_FRAMES, REPLAY_WRITE_BUFFERS, REPLAY_FEED_TICKS, REPLAY_CAP_BYTES and REPLAY_RESERVE_BYTES.",
                );
                for name in ["recording_space", "file_size"] {
                    self.add(
                        name,
                        Unchecked,
                        json!("No valid layout"),
                        "Correct the layout and rerun doctor.",
                    );
                }
            }
        }
    }
}

// Keep the descriptor alive throughout restart validation, without acquiring a lock.
fn existing_session(path: &Path) -> Result<bool> {
    Session::validate_path(path)?;
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    let dir = Session::open_private(path)?;
    let anchor = format!("/proc/self/fd/{}", dir.as_raw_fd());
    Session::validate_restart(Path::new(&anchor))?;
    Ok(true)
}

fn shared_status(short: bool, fresh: bool) -> Status {
    // Only run can measure space after reclaiming a previous domain.
    match (short, fresh) {
        (false, _) => Pass,
        (true, true) => Fail,
        (true, false) => Warn,
    }
}

fn inspect(session: &Path, root: &Path, options: &[String]) -> Checks {
    let mut checks = Checks::default();
    let existing = existing_session(session);
    let fresh = matches!(existing, Ok(false));
    match existing {
        Ok(false) => checks.add("session", Pass, json!("unused path"), ""),
        Ok(true) => checks.add("session", Warn, json!("private Replay session; marker and control/log paths validated"),
            "Confirm ownership and preserve previous logs before reuse. A valid session may still be running."),
        Err(e) => checks.add("session", Fail, json!(format!("{e:#}")), "Choose an unused literal /dev/shm/NAME. Leave existing directories intact."),
    }
    match fs::File::open("/dev/shm").map_err(anyhow::Error::from).and_then(|dir| Budget::session(&dir)) {
        Ok(budget) => checks.add("shared_memory", shared_status(budget.check().is_err(), fresh),
            json!(budget), "Check df -h /dev/shm. Restart can reclaim its own domain; never remove another session."),
        Err(e) => checks.add("shared_memory", Fail, json!(format!("{e:#}")), "Check the /dev/shm mount and permissions."),
    }
    match Config::parse(session, options) {
        Ok(config) => checks.configuration(&config, root),
        Err(e) => {
            let reason = if e.to_string() == crate::USAGE {
                "expected run options and one Flow per camera".into()
            } else {
                format!("{e:#}")
            };
            checks.add(
                "options",
                Fail,
                json!({"error":reason, "arguments":options}),
                "Check run option order, delay, lag, producer domain and Flow IDs.",
            );
            for name in ["layout", "recording_space", "file_size", "fixed_buffers"] {
                checks.add(
                    name,
                    Unchecked,
                    json!("Invalid run options"),
                    "Correct the options and rerun doctor.",
                );
            }
        }
    }
    runtime_checks(&mut checks);
    checks
}

fn runtime_checks(checks: &mut Checks) {
    match setting("REPLAY_WITHHOLD", u64::MAX) {
        Ok(u64::MAX) => {}
        Ok(tick) => checks.add(
            "fault_injection",
            Warn,
            json!({"withhold_tick":tick}),
            "Unset REPLAY_WITHHOLD unless rehearsing a fault.",
        ),
        Err(e) => checks.add(
            "fault_injection",
            Fail,
            json!(format!("{e:#}")),
            "Unset REPLAY_WITHHOLD.",
        ),
    }
    checks.add("locks", Unchecked, json!("No session or recording directory lock attempted"),
        "Confirm both paths are dedicated to this run. Only startup establishes exclusive ownership.");
    checks.add(
        "recording_io",
        Unchecked,
        json!("No writes, O_TMPFILE, fallocate, Btrfs NOCOW or O_DIRECT alignment test"),
        "Use a supported local recording filesystem. Startup validates the allocated inode.",
    );
    checks.add(
        "io_uring",
        Unchecked,
        json!("No ring creation or fixed-buffer registration"),
        "Verify io_uring policy and locked memory for the recorder account.",
    );
    checks.add(
        "media",
        Unchecked,
        json!("No MXL readers, writers, clock, control socket or telemetry opened"),
        "After startup verify advancing ticks and input_health with replay status SESSION.",
    );
}

pub fn doctor(session: &Path, root: &Path, options: &[String]) -> Result<()> {
    inspect(session, root, options).report(session, root, io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{CAMERA, CAMERA_B, FlowId};

    #[test]
    fn disk_and_file_limits_fail_independently_at_one_byte_short() -> Result<()> {
        let mut layout = StoragePlan::new(2, 25, 160, 1_000_000_000, 20_000_000_000)?;
        let mut checks = Checks::default();
        checks.storage(&layout, Ok(layout.required_bytes));
        assert_eq!(json!(checks.status()), "pass");
        assert_eq!(
            json!(checks)["recording_space"]["evidence"]["frame_range"],
            json!([58, 160])
        );

        checks.storage(&layout, Ok(layout.required_bytes - 1));
        let result = json!(checks);
        assert_eq!(result["recording_space"]["status"], "fail");
        assert_eq!(result["recording_space"]["evidence"]["shortfall_bytes"], 1);
        assert_eq!(result["file_size"]["status"], "pass");
        assert!(
            !result["recording_space"]["action"]
                .as_str()
                .unwrap()
                .is_empty()
        );

        layout.file_size_soft_bytes = Some(layout.recording_bytes - 1);
        checks.storage(&layout, Ok(layout.required_bytes));
        assert_eq!(json!(checks)["recording_space"]["status"], "pass");
        assert_eq!(
            json!(checks)["file_size"]["evidence"]["file_size_shortfall_bytes"],
            1
        );
        assert_eq!(json!(checks.status()), "fail");
        Ok(())
    }

    #[test]
    fn missing_root_is_inconclusive_and_denied_root_is_a_blocker() -> Result<()> {
        let layout = StoragePlan::new(1, 0, 100, 1_000_000_000, 1)?;
        let mut checks = Checks::default();
        for (kind, expected) in [
            (io::ErrorKind::NotFound, "unchecked"),
            (io::ErrorKind::PermissionDenied, "fail"),
        ] {
            let error =
                anyhow::Error::from(io::Error::from(kind)).context("open recording directory");
            checks.storage(&layout, Err(error));
            assert_eq!(json!(checks.status()), expected);
        }
        Ok(())
    }

    #[test]
    fn registration_and_reclamation_are_not_inferred_from_limits() -> Result<()> {
        let mut checks = Checks::default();
        let buffers = Buffers {
            writes_per_camera: 4,
            feed_ticks: 2,
        };
        let pool = FixedBuffers::budget(2, buffers, None)?;
        let bytes = pool.pool_bytes;
        checks.buffers(Ok(pool));
        assert_eq!(json!(checks)["fixed_buffers"]["evidence"]["slots"], 24);
        assert_eq!(json!(checks.status()), "pass");
        checks.buffers(FixedBuffers::budget(2, buffers, Some(bytes - 1)));
        assert_eq!(
            json!(checks)["fixed_buffers"]["evidence"]["memlock_shortfall_bytes"],
            1
        );
        assert_eq!(json!(checks.status()), "warn");
        checks.report(Path::new("example"), Path::new("root"), Vec::new())?;
        assert_eq!(json!(shared_status(true, false)), "warn");
        assert_eq!(json!(shared_status(true, true)), "fail");
        assert_eq!(json!(shared_status(false, true)), "pass");
        Ok(())
    }

    #[test]
    fn external_inputs_are_identified_in_camera_order_without_readers() -> Result<()> {
        let config = Config {
            offset: 0,
            lag: 3,
            dual: true,
            delay: 5,
            external: Some("/dev/shm/example".into()),
            flows: [FlowId::parse(CAMERA_B)?, FlowId::parse(CAMERA)?],
        };
        let mut checks = Checks::default();
        checks.inputs(&config);
        let result = json!(checks);
        assert_eq!(result["external_inputs"]["status"], "unchecked");
        assert_eq!(
            result["external_inputs"]["evidence"]["input_flows"],
            json!([CAMERA_B, CAMERA])
        );
        assert_eq!(result["external_inputs"]["evidence"]["minimum_history"], 5);
        Ok(())
    }

    #[test]
    fn invalid_session_and_options_still_return_separate_diagnostics() {
        let session = Path::new("invalid");
        let root = Path::new("unused");
        let checks = inspect(session, root, &["--lag".into(), "1".into()]);
        let mut output = Vec::new();
        assert!(checks.report(session, root, &mut output).is_err());
        let report: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(report["session"], "invalid");
        assert_eq!(report["root"], "unused");
        assert_eq!(report["status"], "fail");
        let result = &report["checks"];
        for name in ["session", "options"] {
            assert_eq!(result[name]["status"], "fail");
        }
        for name in [
            "locks",
            "recording_space",
            "recording_io",
            "io_uring",
            "media",
        ] {
            assert_eq!(result[name]["status"], "unchecked");
        }
    }
}
