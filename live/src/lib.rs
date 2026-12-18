use anyhow::{Result, ensure};
pub mod storage;
mod video;
use serde_json::json;
use std::{
    ffi::{CString, c_char},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
pub use video::{group, proxy};

pub const BYTES: usize = 1920 * 1080 / 6 * 16;
pub const TICK: Duration = Duration::from_millis(20);
pub const CAMERA: &str = "bcb14d25-01ed-4522-bb9a-e3b3f4367501";
pub const PROGRAM: &str = "bcb14d25-01ed-4522-bb9a-e3b3f4367502";

pub fn domain() -> PathBuf {
    std::env::var_os("REPLAY_DOMAIN")
        .map(PathBuf::from)
        .expect("set REPLAY_DOMAIN to a fresh directory under /dev/shm")
}

unsafe extern "C" {
    fn connect_flow(domain: *const c_char, flow: *const c_char, publish: bool) -> i32;
    fn disconnect_flow();
    fn current_index() -> u64;
    fn publish_frame(index: u64, data: *const u8, len: usize) -> i32;
    fn receive_frame(index: u64, data: *mut u8, len: usize) -> i32;
}

pub struct Flow(std::marker::PhantomData<*mut ()>);
static OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
impl Flow {
    pub fn open(id: &str, publish: bool) -> Result<Self> {
        let path = CString::new(domain().as_os_str().as_encoded_bytes())?;
        let name = if id == CAMERA { "Camera" } else { "Program" };
        let def = json!({"id":id,"label":name,"description":name,"parents":[],
            "tags":{"urn:x-nmos:tag:grouphint/v1.0":[format!("{name}:Video")]},
            "format":"urn:x-nmos:format:video","media_type":"video/v210",
            "grain_rate":{"numerator":50,"denominator":1},"colorspace":"BT709",
            "frame_width":1920,"frame_height":1080,"interlace_mode":"progressive",
            "components":[{"name":"Y","width":1920,"height":1080,"bit_depth":10},
                {"name":"Cb","width":960,"height":1080,"bit_depth":10},
                {"name":"Cr","width":960,"height":1080,"bit_depth":10}]});
        let flow = CString::new(if publish {
            def.to_string()
        } else {
            id.to_owned()
        })?;
        ensure!(
            !OPEN.swap(true, std::sync::atomic::Ordering::SeqCst),
            "only one flow per process"
        );
        let rc = unsafe { connect_flow(path.as_ptr(), flow.as_ptr(), publish) };
        ensure!(rc == 0, "MXL open {name}: {rc}");
        Ok(Self(std::marker::PhantomData))
    }
    pub fn now() -> u64 {
        unsafe { current_index() }
    }
    pub fn publish(&mut self, index: u64, frame: &[u8]) -> Result<()> {
        let rc = unsafe { publish_frame(index, frame.as_ptr(), frame.len()) };
        ensure!(rc == 0, "MXL write {index}: {rc}");
        Ok(())
    }
    pub fn read(&mut self, index: u64, frame: &mut [u8]) -> Result<bool> {
        let rc = unsafe { receive_frame(index, frame.as_mut_ptr(), frame.len()) };
        ensure!(rc == 0 || rc == -1, "MXL read {index}: {rc}");
        Ok(rc == 0)
    }
}
impl Drop for Flow {
    fn drop(&mut self) {
        unsafe { disconnect_flow() };
        OPEN.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}
pub fn pace(next: &mut Instant) {
    *next += TICK;
    thread::sleep(next.saturating_duration_since(Instant::now()));
}
