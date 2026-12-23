//! Shared-memory MXL endpoints for progressive v210 at 50 fps.
mod proxy;
pub use proxy::publication_offset;
pub use proxy::{PROXY_BYTES, ProxyObservation, ProxyPair, ProxyReader, ProxySample, ProxyWriter};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
    ptr::null_mut,
    time::{Duration, Instant},
};

pub const BYTES: usize = 5_529_600;
/// Physical slots in addition to the desired lookback: current head
/// and the next write destination hidden by the discrete MXL reader.
pub const HISTORY_OVERHEAD: u64 = 2;
pub const CLF_TAG: &str = "replay:clf:process-list";
pub const PROFILE_TAG: &str = "replay:clf:profile";
pub const CLIPPING_TAG: &str = "replay:clf:output-clipping";
fn clipping_token(token: &str) -> Option<&'static str> {
    ["noClip", "sdiClip", "narrowClip", "ebur103Clip"]
        .into_iter()
        .find(|&known| known == token)
}
const LUT33: &str = "http://www.smpte-ra.org/ns/2136-10/2026#Live_Broadcast_LUT33";
const LUT65: &str = "http://www.smpte-ra.org/ns/2136-10/2026#Live_Broadcast_LUT65";
fn broadcast_profile(uri: &str) -> Option<&'static str> {
    [LUT33, LUT65].into_iter().find(|known| *known == uri)
}
const PERIOD_NS: u64 = 20_000_000;
/// Last 50 Hz Grain boundary representable on the SDK's nanosecond clock.
pub const MAX_CLOCK_INDEX: u64 = u64::MAX / PERIOD_NS;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FlowId([u8; 36]);

impl std::fmt::Debug for FlowId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text())
    }
}

impl FlowId {
    pub fn parse(value: &str) -> Result<Self> {
        let bytes: [u8; 36] = value
            .as_bytes()
            .try_into()
            .map_err(|_| anyhow::anyhow!("expected Flow UUID"))?;
        for (i, b) in bytes.iter().enumerate() {
            let valid = if matches!(i, 8 | 13 | 18 | 23) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit() && !b.is_ascii_uppercase()
            };
            ensure!(valid, "expected lowercase Flow UUID");
        }
        Ok(Self(bytes))
    }

    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.0).expect("ASCII Flow UUID")
    }
}

impl serde::Serialize for FlowId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.text())
    }
}

/// Bounded copy of the local CLF tag for allocation-free status snapshots.
/// A present but ambiguous tag is distinct from an untagged Flow.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct Grade {
    parent: Option<FlowId>,
    process_list: Option<ProcessId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipping: Option<&'static str>,
}

#[derive(Clone, Copy, Debug)]
struct ProcessId([u8; 256]);

impl ProcessId {
    fn text(&self) -> &str {
        let id = std::str::from_utf8(&self.0).expect("copied UTF-8");
        id.trim_end_matches('\0')
    }
}

impl serde::Serialize for ProcessId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.text())
    }
}

impl Grade {
    pub fn process_list(&self) -> Option<&str> {
        self.process_list.as_ref().map(ProcessId::text)
    }

    pub fn from_definition(def: &Value) -> Option<Self> {
        fn single(value: &Value) -> Option<&str> {
            match value.as_array()?.as_slice() {
                [item] => item.as_str(),
                _ => None,
            }
        }
        let tag = def["tags"].get(CLF_TAG)?;
        let parent = single(&def["parents"])
            .filter(|id| Some(*id) != def["id"].as_str())
            .and_then(|id| FlowId::parse(id).ok());
        let process_list = single(tag)
            .filter(|id| {
                !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
            })
            .map(|id| {
                let mut bytes = [0; 256];
                bytes[..id.len()].copy_from_slice(id.as_bytes());
                ProcessId(bytes)
            });
        Some(Self {
            parent,
            process_list,
            profile: single(&def["tags"][PROFILE_TAG]).and_then(broadcast_profile),
            clipping: single(&def["tags"][CLIPPING_TAG]).and_then(clipping_token),
        })
    }
}

#[repr(C)]
struct Endpoint {
    instance: *mut c_void,
    writer: *mut c_void,
    reader: *mut c_void,
    history: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Part {
    bytes: *const u8,
    len: usize,
}

unsafe extern "C" {
    fn mxlGetFlowDef(
        instance: *mut c_void,
        id: *const c_char,
        buffer: *mut c_char,
        size: *mut usize,
    ) -> i32;
    fn mxlGetTime() -> u64;
    fn replay_open(
        ep: &mut Endpoint,
        path: *const c_char,
        flow: *const c_char,
        publish: bool,
        small: bool,
    ) -> i32;
    fn replay_close(ep: &mut Endpoint);
    fn replay_prefault_fresh(ep: &mut Endpoint) -> i32;
    fn replay_prepare(ep: &mut Endpoint, index: u64, bytes: *const u8, len: usize) -> i32;
    fn replay_commit(ep: &mut Endpoint, index: u64) -> i32;
    fn replay_cancel(ep: &mut Endpoint);
    fn replay_publish(ep: &mut Endpoint, index: u64, bytes: *const u8, len: usize) -> i32;
    fn replay_publish_bands(ep: &mut Endpoint, index: u64, parts: *const Part, count: usize)
    -> i32;
    fn replay_compare(ep: *mut Endpoint, index: u64, expected: *const u8, len: usize) -> i32;
    fn replay_read(
        ep: &mut Endpoint,
        index: u64,
        bytes: *mut u8,
        len: usize,
        timeout_ns: u64,
    ) -> i32;
}

// SDK timestamp-to-index conversion rounds to the nearest Grain. Replay
// schedules against the last boundary reached, including the second half
// of each 20 ms period. Preserve the invalid-clock sentinel.
fn elapsed_index(ns: u64) -> u64 {
    match ns {
        0 | u64::MAX => u64::MAX,
        _ => ns / PERIOD_NS,
    }
}

/// Most recent 50 fps TAI boundary, or u64::MAX for an unavailable clock.
pub fn now() -> u64 {
    // SAFETY: the SDK clock accessor has no parameters or endpoint lifetime.
    elapsed_index(unsafe { mxlGetTime() })
}

#[test]
fn elapsed_index_never_advances_half_a_period_early() {
    let index = 89_900_000_001;
    let start = index * PERIOD_NS;
    for phase in [0, 1, 9_999_999, 10_000_000, 10_000_001, 19_999_999] {
        assert_eq!(elapsed_index(start + phase), index);
    }
    assert_eq!(elapsed_index(start + PERIOD_NS), index + 1);
    assert_eq!(elapsed_index(0), u64::MAX);
    assert_eq!(elapsed_index(u64::MAX), u64::MAX);
}

fn boundary(index: u64) -> Result<(u64, u64)> {
    let target = index
        .checked_mul(PERIOD_NS)
        .context("MXL timestamp overflow")?;
    // SAFETY: the SDK clock accessor has no parameters or endpoint lifetime.
    let ns = unsafe { mxlGetTime() };
    ensure!(ns != 0 && ns != u64::MAX, "MXL clock unavailable");
    Ok((target, ns))
}

/// Time remaining until a 50 Hz boundary, on the same TAI clock as now().
pub fn until(index: u64) -> Result<Duration> {
    let (target, ns) = boundary(index)?;
    Ok(Duration::from_nanos(target.saturating_sub(ns)))
}

/// Elapsed TAI microseconds since an output tick, rounded down so a
/// publication just inside its period never counts as a late frame.
pub fn publication_offset_us(index: u64) -> Result<u64> {
    let (target, ns) = boundary(index)?;
    Ok(ns
        .checked_sub(target)
        .context("MXL clock moved before publication boundary")?
        / 1000)
}

fn check(rc: i32) -> Result<()> {
    match rc {
        0 => Ok(()),
        -1 => anyhow::bail!("cannot create MXL instance"),
        -2 => anyhow::bail!("incompatible MXL flow configuration"),
        -3 => anyhow::bail!("invalid, incomplete or overwritten grain"),
        -4 => anyhow::bail!("timed out waiting for the first grain"),
        -5 => anyhow::bail!("timed out waiting for grain"),
        -6 => anyhow::bail!("grain outside readable history"),
        -7 => anyhow::bail!("grain index mismatch"),
        -8 => anyhow::bail!("invalid grain layout or payload"),
        -9 => anyhow::bail!("incomplete grain slices"),
        -10 => anyhow::bail!("grain failed post-read validation"),
        -11 => anyhow::bail!("expected an unused MXL history"),
        -12 => anyhow::bail!("grain payload mismatch"),
        _ => anyhow::bail!("MXL status {rc}"),
    }
}

fn video_definition(flow: &str) -> Value {
    definition_for(flow, 1920, 1080)
}

fn definition_for(flow: &str, width: u32, height: u32) -> Value {
    json!({
        "id": flow, "label": flow, "description": "Replay video", "parents": [],
        "tags": {"urn:x-nmos:tag:grouphint/v1.0": [format!("{flow}:Video")]},
        "format": "urn:x-nmos:format:video", "media_type": "video/v210",
        "grain_rate": {"numerator": 50, "denominator": 1}, "colorspace": "BT709",
        "frame_width": width, "frame_height": height, "interlace_mode": "progressive",
        "components": [
            {"name":"Y","width":width,"height":height,"bit_depth":10},
            {"name":"Cb","width":width/2,"height":height,"bit_depth":10},
            {"name":"Cr","width":width/2,"height":height,"bit_depth":10}
        ]
    })
}

impl Endpoint {
    fn open(domain: &Path, flow: &str, definition: Option<Value>) -> Result<Self> {
        Self::open_video(domain, flow, definition, false)
    }
    fn open_video(
        domain: &Path,
        flow: &str,
        definition: Option<Value>,
        small: bool,
    ) -> Result<Self> {
        let path = CString::new(domain.as_os_str().as_encoded_bytes())?;
        let publish = definition.is_some();
        let arg = if let Some(definition) = definition {
            // The SDK uses domain-wide history. Its 200 ms default gives ten slots.
            let options = domain.join("options.json");
            if options.try_exists()? {
                let config: serde_json::Value = serde_json::from_slice(&std::fs::read(options)?)?;
                if let Some(ns) = config.get("urn:x-mxl:option:history_duration/v1.0") {
                    ensure!(
                        ns.as_f64()
                            .is_some_and(|n| (40_000_000.0..360_000_000.0).contains(&n)),
                        "MXL history must provide 2 to 17 frames"
                    );
                }
            }
            CString::new(definition.to_string())?
        } else {
            CString::new(flow)?
        };
        let mut ep = Self {
            instance: null_mut(),
            writer: null_mut(),
            reader: null_mut(),
            history: 0,
        };
        // The SDK consumes both strings during open. Drop also handles partial opens.
        check(unsafe { replay_open(&mut ep, path.as_ptr(), arg.as_ptr(), publish, small) })
            .with_context(|| format!("open MXL flow {flow} in {}", domain.display()))?;
        Ok(ep)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        unsafe { replay_close(self) };
    }
}

pub struct Writer(Endpoint);

/// A complete copy in an open SDK slot. Dropping cancels publication;
/// cancellation cannot restore the old contents of the reserved slot.
#[must_use]
pub struct Prepared<'a> {
    writer: &'a mut Writer,
    index: u64,
    open: bool,
}

impl Prepared<'_> {
    /// Advance the Flow head and make all slices available together.
    pub fn commit(mut self) -> Result<()> {
        // The exclusive writer borrow spans the entire open interval.
        check(unsafe { replay_commit(&mut self.writer.0, self.index) })?;
        self.open = false;
        Ok(())
    }
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        if self.open {
            // Includes failed commit, early return and unwinding.
            unsafe { replay_cancel(&mut self.writer.0) }
        }
    }
}
pub struct Reader(Endpoint, Value);

#[cfg(test)]
fn validate_video(flow: &str, buffer: &[u8], size: usize) -> Result<Value> {
    validate_layout(flow, buffer, size, 1920, 1080)
}
fn validate_layout(flow: &str, buffer: &[u8], size: usize, w: u32, h: u32) -> Result<Value> {
    let definition = buffer.get(..size).context("invalid MXL definition size")?;
    let definition =
        CStr::from_bytes_with_nul(definition).context("invalid MXL definition terminator")?;
    let data: Value = serde_json::from_slice(definition.to_bytes())?;
    ensure!(
        data["id"] == flow
            && data["format"] == "urn:x-nmos:format:video"
            && data["media_type"] == "video/v210",
        "expected a v210 video Flow with the requested ID"
    );
    // MXL normalizes the rate in the native config and defaults an omitted denominator to 1.
    let rate = &data["grain_rate"];
    let numerator = rate["numerator"]
        .as_i64()
        .context("expected integer grain_rate numerator")?;
    let denominator = rate
        .get("denominator")
        .map_or(Some(1), Value::as_i64)
        .context("expected integer grain_rate denominator")?;
    ensure!(
        denominator > 0 && denominator.checked_mul(50) == Some(numerator),
        "expected 50 Hz grain_rate"
    );
    ensure!(
        data["frame_width"] == w
            && data["frame_height"] == h
            && data["interlace_mode"] == "progressive"
            && data["colorspace"] == "BT709",
        "expected progressive {w}x{h} BT.709"
    );
    // NMOS defaults to SDR and v210 defaults to narrow range. Explicit nulls are invalid.
    ensure!(
        data.get("transfer_characteristic")
            .is_none_or(|v| v == "SDR")
            && data.get("component_range").is_none_or(|v| v == "NARROW"),
        "expected narrow-range SDR video"
    );
    let components = data["components"]
        .as_array()
        .context("missing video components")?;
    ensure!(components.len() == 3, "expected three components");
    for (name, width) in [("Y", w), ("Cb", w / 2), ("Cr", w / 2)] {
        ensure!(
            components.iter().any(|c| c["name"] == name
                && c["width"] == width
                && c["height"] == h
                && c["bit_depth"] == 10),
            "expected 10-bit 4:2:2 component {name}"
        );
    }
    Ok(data)
}

impl Writer {
    /// Touch the payload pages of a fresh, private rehearsal Flow before
    /// starting its clock. Requires exclusive ownership of the domain.
    /// No Grains are committed. Opening and cancelling leaves incomplete
    /// headers, so discard the domain on failure and never use this to
    /// resume a running Flow.
    pub fn prefault_fresh_history(&mut self) -> Result<()> {
        // SAFETY: only the SDK's writable payload is accessed, between
        // open and cancel. The endpoint stays alive throughout the call.
        check(unsafe { replay_prefault_fresh(&mut self.0) })
    }

    /// Create or open a video flow by UUID.
    pub fn new(domain: &Path, flow: &str) -> Result<Self> {
        Endpoint::open(domain, flow, Some(video_definition(flow))).map(Self)
    }

    /// Create a colour-processed Flow in a fresh output domain. The parent
    /// identifies the unchanged input. The ProcessList ID is a local tag.
    pub fn graded(domain: &Path, flow: FlowId, parent: FlowId, process: &str) -> Result<Self> {
        Self::graded_with_profile(domain, flow, parent, process, None)
    }

    /// A local profile tag carries the exact SMPTE URI, never an inferred size.
    pub fn graded_with_profile(
        domain: &Path,
        flow: FlowId,
        parent: FlowId,
        process: &str,
        profile: Option<&str>,
    ) -> Result<Self> {
        Self::graded_with_tags(domain, flow, parent, process, profile, None)
    }

    pub fn graded_with_tags(
        domain: &Path,
        flow: FlowId,
        parent: FlowId,
        process: &str,
        profile: Option<&str>,
        clipping: Option<&str>,
    ) -> Result<Self> {
        let def = Self::grade_definition(flow, parent, process, profile, clipping)?;
        Endpoint::open(domain, flow.text(), Some(def)).map(Self)
    }

    fn grade_definition(
        flow: FlowId,
        parent: FlowId,
        process: &str,
        profile: Option<&str>,
        clipping: Option<&str>,
    ) -> Result<Value> {
        ensure!(flow != parent, "grade needs a distinct output Flow");
        ensure!(
            !process.trim().is_empty()
                && process.len() <= 256
                && !process.chars().any(char::is_control),
            "invalid ProcessList id"
        );
        let mut def = video_definition(flow.text());
        def["parents"] = json!([parent]);
        def["label"] = json!("Replay grade");
        def["tags"][CLF_TAG] = json!([process]);
        if let Some(uri) = profile {
            ensure!(
                broadcast_profile(uri).is_some(),
                "unsupported broadcast profile"
            );
            def["tags"][PROFILE_TAG] = json!([uri]);
        }
        if let Some(token) = clipping {
            ensure!(
                clipping_token(token).is_some(),
                "unsupported output clipping"
            );
            def["tags"][CLIPPING_TAG] = json!([token]);
        }
        def["component_range"] = json!("NARROW");
        def["transfer_characteristic"] = json!("SDR");
        Ok(def)
    }

    /// Copy one picture before its clock boundary on a single-producer Flow.
    /// This immediately consumes a history slot and invalidates skipped
    /// indices. Readers must allow for that reservation. A raw mapping may
    /// see the bytes; only commit signals a complete Grain.
    pub fn prepare(&mut self, index: u64, frame: &[u8]) -> Result<Prepared<'_>> {
        ensure!(index <= MAX_CLOCK_INDEX, "invalid MXL index");
        ensure!(frame.len() == BYTES, "expected {BYTES} bytes");
        // No pointer to the input survives the synchronous copy.
        check(unsafe { replay_prepare(&mut self.0, index, frame.as_ptr(), frame.len()) })?;
        Ok(Prepared {
            writer: self,
            index,
            open: true,
        })
    }

    /// Publish one complete frame. Indices must increase.
    pub fn publish(&mut self, index: u64, frame: &[u8]) -> Result<()> {
        ensure!(index != u64::MAX, "undefined MXL index");
        ensure!(frame.len() == BYTES, "expected {BYTES} bytes");
        // The bridge copies the frame before returning and retains no slice pointer.
        check(unsafe { replay_publish(&mut self.0, index, frame.as_ptr(), frame.len()) })
            .with_context(|| format!("publish MXL grain {index}"))
    }

    /// Copy ordered, complete v210 scanline groups directly into one
    /// MXL Grain. No partial picture is opened for invalid partitioning.
    pub fn publish_bands<'a>(
        &mut self,
        index: u64,
        bands: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<()> {
        ensure!(index <= MAX_CLOCK_INDEX, "invalid MXL index");
        let mut parts = [Part {
            bytes: std::ptr::null(),
            len: 0,
        }; 128];
        let mut count = 0;
        let mut remaining = BYTES;
        for band in bands {
            ensure!(
                !band.is_empty() && band.len().is_multiple_of(5120) && band.len() <= remaining,
                "invalid v210 band"
            );
            *parts.get_mut(count).context("too many bands")? = Part {
                bytes: band.as_ptr(),
                len: band.len(),
            };
            count += 1;
            remaining -= band.len();
        }
        ensure!(remaining == 0, "incomplete v210 frame");
        // SAFETY: the slices outlive this call. The bridge validates the
        // lengths, copies in sequence, and retains no slice pointers.
        check(unsafe { replay_publish_bands(&mut self.0, index, parts.as_ptr(), count) })
            .with_context(|| format!("publish MXL grain {index}"))
    }
}

impl Reader {
    /// A time-preserving rendition of this input, in the relay's timing
    /// domain. Processing time must fit in downstream sampling slack.
    pub fn graded_writer(
        &self,
        domain: &Path,
        flow: FlowId,
        process: &str,
        profile: &str,
        clipping: &str,
    ) -> Result<Writer> {
        let parent = FlowId::parse(
            self.definition()["id"]
                .as_str()
                .context("missing parent Flow")?,
        )?;
        let mut def =
            Writer::grade_definition(flow, parent, process, Some(profile), Some(clipping))?;
        if let Some(source) = self.source_id()? {
            ensure!(flow != source, "grade Flow collides with Source");
            def["source_id"] = json!(source);
        }
        let offset = publication_offset(self.definition())?;
        if offset != 0 {
            def["tags"][proxy::OFFSET] = json!([offset.to_string()]);
        }
        let ep = Endpoint::open(domain, flow.text(), Some(def.clone()))?;
        ensure!(
            ep.definition(flow.text(), 1920, 1080)? == def,
            "grade Flow definition differs from request"
        );
        Ok(Writer(ep))
    }

    /// The producer's Source is distinct from any local editorial alias.
    /// Legacy unpaired writers can omit this identity.
    pub fn source_id(&self) -> Result<Option<FlowId>> {
        let Some(source) = self.definition().get("source_id") else {
            return Ok(None);
        };
        let id = FlowId::parse(source.as_str().context("expected Source UUID")?)
            .context("invalid production Source")?;
        ensure!(
            self.definition()["id"] != id.text(),
            "Source and Flow must be distinct"
        );
        Ok(Some(id))
    }

    pub fn history(&self) -> u64 {
        self.0.history
    }

    /// Largest distance behind a published head with a readable slot.
    /// The pinned SDK reserves the tail for the next writer. The head
    /// itself also occupies a slot. A copy can still race a later head.
    pub fn max_lookback(&self) -> u64 {
        self.history().saturating_sub(HISTORY_OVERHEAD)
    }
    /// Open an existing narrow-range BT.709 SDR video flow by UUID.
    /// The definition must specify 50 Hz. Omitted transfer and range default to SDR and NARROW.
    pub fn new(domain: &Path, flow: &str) -> Result<Self> {
        let ep = Endpoint::open(domain, flow, None)?;
        let data = ep.definition(flow, 1920, 1080)?;
        Ok(Self(ep, data))
    }
}

impl Endpoint {
    fn compare(&mut self, index: u64, expected: &[u8]) -> Result<()> {
        // SAFETY: the bridge checks layout before memcmp, reads exactly
        // expected.len() bytes at most and retains neither pointer.
        let rc = unsafe { replay_compare(self, index, expected.as_ptr(), expected.len()) };
        check(rc).with_context(|| format!("verify MXL grain {index}"))
    }

    fn definition(&self, flow: &str, w: u32, h: u32) -> Result<Value> {
        let id = CString::new(flow)?;
        let mut definition = [0xff; 16 * 1024];
        let mut size = definition.len();
        // SAFETY: the instance and NUL-terminated ID outlive the call;
        // the SDK receives the precise writable bound including the NUL.
        check(unsafe {
            mxlGetFlowDef(
                self.instance,
                id.as_ptr(),
                definition.as_mut_ptr().cast(),
                &mut size,
            )
        })
        .context("read MXL Flow definition (16 KiB maximum)")?;
        validate_layout(flow, &definition, size, w, h)
    }
}

impl Reader {
    /// Snapshot captured and validated at open, not a query of live state.
    pub fn definition(&self) -> &Value {
        &self.1
    }

    /// Relay this same Flow into a separate, fresh domain. Publish only
    /// byte-identical Grains at their original indices on this writer.
    pub fn relay(&self, domain: &Path) -> Result<Writer> {
        let id = FlowId::parse(self.1["id"].as_str().context("missing Flow id")?)?;
        Endpoint::open(domain, id.text(), Some(self.1.clone())).map(Writer)
    }

    /// Compare one exact Grain in place without waiting. Missing, recycled,
    /// incomplete or unequal Grains all fail verification. No SDK payload
    /// reference escapes the check.
    pub fn verify(&mut self, index: u64, expected: &[u8]) -> Result<()> {
        ensure!(
            index != u64::MAX && expected.len() == BYTES,
            "invalid MXL comparison"
        );
        self.0.compare(index, expected)
    }

    /// Try one exact nonblocking copy. A false result leaves the bytes
    /// unspecified; an empty, incomplete or overwritten Grain is a gap.
    pub fn try_read(&mut self, index: u64, frame: &mut [u8]) -> Result<bool> {
        ensure!(
            index != u64::MAX && frame.len() == BYTES,
            "invalid MXL read"
        );
        // SAFETY: the bridge checks payload size and never retains the slice.
        let rc = unsafe { replay_read(&mut self.0, index, frame.as_mut_ptr(), frame.len(), 0) };
        match rc {
            -10..=-3 => Ok(false),
            _ => check(rc)
                .map(|()| true)
                .with_context(|| format!("sample MXL grain {index}")),
        }
    }

    /// Wait up to `timeout_ms` for the exact grain. Discard the buffer on error.
    pub fn read(&mut self, index: u64, frame: &mut [u8], timeout_ms: u32) -> Result<()> {
        ensure!(index != u64::MAX, "undefined MXL index");
        ensure!(frame.len() == BYTES, "expected {BYTES} bytes");
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.into());
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            // The bridge checks the payload length before copying into this slice.
            let rc = unsafe {
                replay_read(
                    &mut self.0,
                    index,
                    frame.as_mut_ptr(),
                    frame.len(),
                    remaining.as_nanos().try_into()?,
                )
            };
            if rc != -4 || Instant::now() >= deadline {
                return check(rc).with_context(|| format!("read MXL grain {index}"));
            }
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(1)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOW: &str = "bcb14d25-01ed-4522-bb9a-e3b3f4367501";

    fn validate(data: &Value) -> Result<()> {
        let bytes = CString::new(data.to_string())?;
        let buffer = bytes.as_bytes_with_nul();
        validate_video(FLOW, buffer, buffer.len()).map(drop)
    }

    #[test]
    fn clipping_tag_requires_one_known_token() {
        let mut def = video_definition(FLOW);
        def["tags"][CLF_TAG] = json!(["example"]);
        for token in ["noClip", "narrowClip", "sdiClip", "ebur103Clip"] {
            def["tags"][CLIPPING_TAG] = json!([token]);
            assert_eq!(Grade::from_definition(&def).unwrap().clipping, Some(token));
        }
        for bad in [
            json!("sdiClip"),
            json!(["narrowClip", "sdiClip"]),
            json!(["other"]),
        ] {
            def["tags"][CLIPPING_TAG] = bad;
            assert_eq!(Grade::from_definition(&def).unwrap().clipping, None);
        }
    }

    #[test]
    fn only_single_recognized_profile_uris_are_advertised() {
        let mut def = video_definition(FLOW);
        def["tags"][PROFILE_TAG] = json!([LUT65]);
        assert!(Grade::from_definition(&def).is_none());
        def["tags"][CLF_TAG] = json!(["example"]);
        for uri in [LUT33, LUT65] {
            def["tags"][PROFILE_TAG] = json!([uri]);
            assert_eq!(Grade::from_definition(&def).unwrap().profile, Some(uri));
        }
        for bad in [
            json!([LUT33, LUT65]),
            json!(LUT33),
            json!(["other#Live_Broadcast_LUT65"]),
        ] {
            def["tags"][PROFILE_TAG] = bad;
            let g = Grade::from_definition(&def).unwrap();
            assert_eq!(g.profile, None);
            assert_eq!(g.process_list(), Some("example"));
        }
    }

    #[test]
    fn ambiguous_grade_metadata_never_silently_selects_a_parent_or_id() {
        let mut def = video_definition(FLOW);
        assert!(Grade::from_definition(&def).is_none());
        def["parents"] = json!([FLOW]);
        for invalid in [
            json!(["a", "b"]),
            json!(["a\nb"]),
            json!(["x".repeat(257)]),
            json!(null),
        ] {
            def["tags"][CLF_TAG] = invalid;
            let grade = Grade::from_definition(&def).unwrap();
            assert_eq!(json!(grade), json!({"parent":null,"process_list":null}));
        }
        def["parents"] = json!([FLOW, FLOW]);
        def["tags"][CLF_TAG] = json!(["é".repeat(128)]);
        let grade = Grade::from_definition(&def).unwrap();
        assert_eq!(
            json!(grade),
            json!({"parent":null,"process_list":"é".repeat(128)})
        );
    }

    #[test]
    fn video_definition_accepts_sdk_defaults_and_equivalent_rates() -> Result<()> {
        let mut data = video_definition(FLOW);
        validate(&data)?;
        data["grain_rate"] = json!({"numerator": 50});
        validate(&data)?;
        data["grain_rate"] = json!({"numerator": 50000, "denominator": 1000});
        data["transfer_characteristic"] = json!("SDR");
        data["component_range"] = json!("NARROW");
        data["components"].as_array_mut().unwrap().reverse();
        validate(&data)
    }

    #[test]
    fn video_definition_requires_an_exact_positive_50_hz_rate() {
        let mut data = video_definition(FLOW);
        data.as_object_mut().unwrap().remove("grain_rate");
        assert!(validate(&data).is_err());
        for rate in [
            json!(null),
            json!(50),
            json!({"denominator": 1}),
            json!({"numerator": "50"}),
            json!({"numerator": 50.5}),
            json!({"numerator": 50, "denominator": null}),
            json!({"numerator": 0, "denominator": 0}),
            json!({"numerator": -50, "denominator": -1}),
            json!({"numerator": 50, "denominator": 2}),
            json!({"numerator": 50000, "denominator": 1001}),
            json!({"numerator": 50, "denominator": i64::MAX}),
        ] {
            data["grain_rate"] = rate;
            assert!(validate(&data).is_err(), "accepted {}", data["grain_rate"]);
        }
    }

    #[test]
    fn video_definition_rejects_incompatible_color_and_layout() {
        for (path, value) in [
            ("/id", json!("other")),
            ("/media_type", json!("video/v210a")),
            ("/frame_height", json!(540)),
            ("/interlace_mode", json!("interlaced_tff")),
            ("/colorspace", json!("BT2020")),
            ("/components/1/name", json!("Cr")),
            ("/components/2/width", json!(1920)),
            ("/components/0/bit_depth", json!(8)),
            ("/transfer_characteristic", json!("PQ")),
            ("/transfer_characteristic", json!("HLG")),
            ("/transfer_characteristic", json!(null)),
            ("/component_range", json!("FULL")),
            ("/component_range", json!(null)),
        ] {
            let mut data = video_definition(FLOW);
            data["transfer_characteristic"] = json!("SDR");
            data["component_range"] = json!("NARROW");
            *data.pointer_mut(path).unwrap() = value;
            assert!(validate(&data).is_err(), "accepted {path}");
        }
    }

    #[test]
    fn video_definition_checks_sdk_size_and_terminator() -> Result<()> {
        let mut buffer = video_definition(FLOW).to_string().into_bytes();
        buffer.resize(16 * 1024 - 1, b' ');
        buffer.push(0);
        validate_video(FLOW, &buffer, buffer.len())?;
        for size in [0, 1, buffer.len() - 1, buffer.len() + 1, usize::MAX] {
            assert!(
                validate_video(FLOW, &buffer, size).is_err(),
                "accepted size {size}"
            );
        }
        let middle = buffer.len() / 2;
        buffer[middle] = 0;
        assert!(validate_video(FLOW, &buffer, buffer.len()).is_err());
        Ok(())
    }

    #[test]
    fn preparing_history_never_publishes_or_replaces_a_committed_picture() -> Result<()> {
        let domain = tempfile::tempdir()?;
        let path = domain.path();
        let mut writer = Writer::new(path, FLOW)?;
        let mut reader = Reader::new(path, FLOW)?;
        let mut bytes = vec![0; BYTES];
        let t = now();
        let before = reader
            .observe_monitor_for(t, &mut bytes, Duration::ZERO)?
            .status;
        writer.prefault_fresh_history()?;
        assert!(writer.prefault_fresh_history().is_err());
        assert_eq!(
            reader
                .observe_monitor_for(t, &mut bytes, Duration::ZERO)?
                .status,
            before
        );
        for i in 0..reader.history() * 2 {
            assert!(!reader.try_read(i, &mut bytes)?);
        }
        let mut input = vec![1; BYTES];
        for i in 0..=reader.history() {
            input.fill(u8::try_from(i + 1)?);
            writer.publish(t + i, &input)?;
            assert!(writer.prefault_fresh_history().is_err());
            assert!(reader.try_read(t + i, &mut bytes)?);
            assert_eq!(input, bytes);
        }
        Ok(())
    }

    #[test]
    fn prepared_frames_require_commit_even_after_wrap_and_cancel() -> Result<()> {
        let domain = tempfile::tempdir()?;
        let mut writer = Writer::new(domain.path(), FLOW)?;
        writer.prefault_fresh_history()?;
        let mut reader = Reader::new(domain.path(), FLOW)?;
        let t = now();
        let mut bytes = vec![23; BYTES];
        let mut observed = vec![0; BYTES];
        assert!(writer.prepare(t, &bytes[1..]).is_err());
        assert!(writer.prepare(u64::MAX, &bytes).is_err());
        for i in 0..=reader.history() * 2 {
            let index = t + i;
            let pending = writer.prepare(index, &bytes)?;
            assert!(!reader.try_read(index, &mut observed)?);
            assert!(reader.verify(index, &bytes).is_err());
            if i > 0 {
                reader.verify(index - 1, &bytes)?;
            }
            bytes[0] ^= 1;
            pending.commit()?;
            bytes[0] ^= 1;
            reader.verify(index, &bytes)?;
        }
        let next = t + reader.history() * 2 + 1;
        drop(writer.prepare(next, &bytes)?);
        assert!(!reader.try_read(next, &mut observed)?);
        reader.verify(next - 1, &bytes)?;
        writer.publish(next + 1, &bytes)?;
        reader.verify(next + 1, &bytes)?;
        assert!(reader.verify(next, &bytes).is_err());
        Ok(())
    }

    #[test]
    fn in_place_verification_requires_complete_exact_grain() -> Result<()> {
        let domain = tempfile::tempdir()?;
        let mut writer = Writer::new(domain.path(), FLOW)?;
        let mut reader = Reader::new(domain.path(), FLOW)?;
        let t = now();
        let mut bytes = vec![23; BYTES];
        assert!(reader.verify(t, &bytes).is_err());
        writer.publish(t, &bytes)?;
        reader.verify(t, &bytes)?;
        assert!(reader.verify(u64::MAX, &bytes).is_err());
        assert!(reader.verify(t, &bytes[1..]).is_err());
        assert!(reader.verify(t + 1, &bytes).is_err());
        for pos in [0, BYTES / 2, BYTES - 1] {
            bytes[pos] ^= 1;
            assert_eq!(
                reader
                    .verify(t, &bytes)
                    .unwrap_err()
                    .root_cause()
                    .to_string(),
                "grain payload mismatch"
            );
            bytes[pos] ^= 1;
        }
        let next = t + reader.history();
        writer.publish(next, &bytes)?;
        assert!(reader.verify(t, &bytes).is_err());
        reader.verify(next, &bytes)
    }

    #[test]
    fn exact_reads_reject_gaps_and_recycled_slots() -> Result<()> {
        let domain = tempfile::tempdir()?;
        let path = domain.path();
        assert!(Reader::new(path, FLOW).is_err());
        let mut writer = Writer::new(path, FLOW)?;
        let mut reader = Reader::new(path, FLOW)?;
        assert_eq!(reader.history(), 10);
        let index = now();
        let mut output = vec![0; BYTES];
        let mut input = vec![123; BYTES];
        assert!(reader.read(index, &mut output, 0).is_err());
        assert!(!reader.try_read(index, &mut output)?);
        assert!(writer.publish(index, &input[..BYTES - 1]).is_err());
        writer.publish(index, &input)?;
        assert!(reader.try_read(index, &mut output)?);
        assert_eq!(input, output);
        let wait = Duration::from_millis(2);
        output.fill(0);
        assert_eq!(
            reader.observe_monitor_for(index, &mut output, wait)?.status,
            ProxySample::Complete
        );
        assert_eq!(input, output);
        assert_eq!(
            reader
                .observe_monitor_for(index + 1, &mut output, wait)?
                .status,
            ProxySample::Pending
        );
        assert!(
            reader
                .observe_monitor_for(index, &mut output[..PROXY_BYTES], wait)
                .is_err()
        );
        assert!(!reader.try_read(index + 1, &mut output)?);
        assert!(writer.publish(index, &input).is_err());
        reader.read(index, &mut output, 0)?;
        assert_eq!(output, input);
        let start = Instant::now();
        assert!(reader.read(index + 1, &mut output, 5).is_err());
        assert!(start.elapsed() < Duration::from_secs(1));
        input.fill(42);
        writer.publish(index + 2, &input)?;
        assert!(reader.read(index + 1, &mut output, 0).is_err());
        assert!(!reader.try_read(index + 1, &mut output)?);
        // Before any physical wrap, the oldest picture is already
        // hidden when it aliases the writer's next destination.
        writer.publish(index + 8, &input)?;
        assert_eq!(reader.max_lookback(), 8);
        assert!(reader.try_read(index, &mut output)?);
        assert!(output.iter().all(|&v| v == 123));
        writer.publish(index + 9, &input)?;
        assert!(!reader.try_read(index, &mut output)?);
        writer.publish(index + 10, &input)?;
        assert!(reader.read(index, &mut output, 0).is_err());
        assert!(!reader.try_read(index, &mut output)?);
        reader.read(index + 10, &mut output, 0)?;
        assert_eq!(output, input);

        // Simulate a dirty slot: the SDK range check alone accepts this header.
        use std::os::unix::fs::FileExt;
        let slot = path.join(format!("{FLOW}.mxl-flow/grains/data.{}", index % 10));
        let file = std::fs::OpenOptions::new().write(true).open(slot)?;
        // mxlGrainInfo.index follows the two u32 version and size fields.
        file.write_all_at(&index.to_ne_bytes(), 8)?;
        let stale = reader.observe_monitor_for(index + 10, &mut output, wait)?;
        assert_eq!(stale.status, ProxySample::WrongIndex);
        assert!(!stale.rechecked_slices);
        assert!(!reader.try_read(index + 10, &mut output)?);
        assert!(reader.read(index + 10, &mut output, 0).is_err());
        Ok(())
    }
}
