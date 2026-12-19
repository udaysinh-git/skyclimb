//! The icon and widget detector: OmniParser v2's `icon_detect` (a YOLOv8 graph, one class,
//! "interactable element") as ONNX, run on the CPU through the ONNX Runtime that sherpa-onnx
//! already links statically into the workspace (1.28.2, C API 28). Loaded on demand; never run in
//! the idle path. The store works without it.

use std::ffi::{CStr, c_char};
use std::ptr;

use ort_sys::*;
// Links the static ONNX Runtime that sherpa-onnx ships (OrtGetApiBase comes from it).
use sherpa_onnx_sys as _;

use crate::frame::{Frame, rgb};
use crate::geom::Rect;
use crate::perceive::IconDetector;

const API: u32 = 28;

pub struct Detector {
    api: &'static OrtApi,
    env: *mut OrtEnv,
    session: *mut OrtSession,
    mem: *mut OrtMemoryInfo,
    input: std::ffi::CString,
    output: std::ffi::CString,
    pub size: i32,
    pub threshold: f32,
    pub version: String,
}

// SAFETY: an OrtSession may be run from any thread, one Run at a time; Detector is used by one
// thread at a time (`&mut self`).
unsafe impl Send for Detector {}

fn status(api: &OrtApi, s: OrtStatusPtr) -> Result<(), String> {
    if s.0.is_null() {
        return Ok(());
    }
    // SAFETY: a non-null status from the API; its message lives until ReleaseStatus.
    unsafe {
        let msg = CStr::from_ptr((api.GetErrorMessage)(s.0)).to_string_lossy().into_owned();
        (api.ReleaseStatus)(s.0);
        Err(msg)
    }
}

/// The runtime's version string, without loading a model.
pub fn runtime_version() -> String {
    // SAFETY: OrtGetApiBase is the runtime's entry point and returns a static table.
    unsafe {
        let base = OrtGetApiBase();
        CStr::from_ptr(((*base).GetVersionString)()).to_string_lossy().into_owned()
    }
}

impl Detector {
    /// Loads the model with `threads` intra-op threads and the CPU memory arena off (it otherwise
    /// keeps hundreds of MB after one run).
    pub fn load(path: &std::path::Path, threads: i32) -> Result<Detector, String> {
        // SAFETY: plain C API calls; every out pointer is checked through `status`, and objects
        // are released in Drop.
        unsafe {
            let base = OrtGetApiBase();
            let api_ptr = ((*base).GetApi)(API);
            if api_ptr.is_null() {
                return Err(format!("ONNX Runtime does not offer C API {API}"));
            }
            let api: &'static OrtApi = &*api_ptr;
            let version = CStr::from_ptr(((*base).GetVersionString)()).to_string_lossy().into_owned();
            let mut env = ptr::null_mut();
            status(
                api,
                (api.CreateEnv)(OrtLoggingLevel::ORT_LOGGING_LEVEL_ERROR, c"perceive".as_ptr(), &mut env),
            )?;
            let mut so = ptr::null_mut();
            status(api, (api.CreateSessionOptions)(&mut so))?;
            let opts = (|| -> Result<(), String> {
                status(api, (api.SetIntraOpNumThreads)(so, threads))?;
                status(api, (api.SetInterOpNumThreads)(so, 1))?;
                status(api, (api.DisableCpuMemArena)(so))?;
                status(
                    api,
                    (api.SetSessionGraphOptimizationLevel)(so, GraphOptimizationLevel::ORT_ENABLE_ALL),
                )?;
                Ok(())
            })();
            if let Err(e) = opts {
                (api.ReleaseSessionOptions)(so);
                (api.ReleaseEnv)(env);
                return Err(e);
            }
            let wide: Vec<u16> = path.as_os_str().encode_wide_z();
            let mut session = ptr::null_mut();
            let r = status(api, (api.CreateSession)(env, wide.as_ptr(), so, &mut session));
            (api.ReleaseSessionOptions)(so);
            if let Err(e) = r {
                (api.ReleaseEnv)(env);
                return Err(format!("load {}: {e}", path.display()));
            }
            let mut alloc = ptr::null_mut();
            status(api, (api.GetAllocatorWithDefaultOptions)(&mut alloc))?;
            let name = |input: bool| -> Result<std::ffi::CString, String> {
                let mut p: *mut c_char = ptr::null_mut();
                if input {
                    status(api, (api.SessionGetInputName)(session, 0, alloc, &mut p))?;
                } else {
                    status(api, (api.SessionGetOutputName)(session, 0, alloc, &mut p))?;
                }
                let s = CStr::from_ptr(p).to_owned();
                let _ = status(api, (api.AllocatorFree)(alloc, p.cast()));
                Ok(s)
            };
            let input = name(true)?;
            let output = name(false)?;
            // Input size from the model when fixed, else 640.
            let mut size = 640;
            let mut ti = ptr::null_mut();
            if status(api, (api.SessionGetInputTypeInfo)(session, 0, &mut ti)).is_ok() {
                let mut tinfo = ptr::null();
                if status(api, (api.CastTypeInfoToTensorInfo)(ti, &mut tinfo)).is_ok() {
                    let mut n = 0usize;
                    if status(api, (api.GetDimensionsCount)(tinfo, &mut n)).is_ok() && n == 4 {
                        let mut dims = [0i64; 4];
                        if status(api, (api.GetDimensions)(tinfo, dims.as_mut_ptr(), 4)).is_ok() && dims[2] > 0 {
                            size = dims[2] as i32;
                        }
                    }
                }
                (api.ReleaseTypeInfo)(ti);
            }
            let mut mem = ptr::null_mut();
            status(
                api,
                (api.CreateCpuMemoryInfo)(OrtAllocatorType::OrtDeviceAllocator, OrtMemType::OrtMemTypeDefault, &mut mem),
            )?;
            Ok(Detector {
                api,
                env,
                session,
                mem,
                input,
                output,
                size,
                threshold: 0.05,
                version,
            })
        }
    }

    /// Runs on region `r` of `f` (letterboxed to the model size); boxes in frame pixels.
    pub fn run(&mut self, f: &Frame, r: Rect) -> Result<Vec<(Rect, f32)>, String> {
        let r = r.clip_to(&f.bounds());
        if r.is_empty() {
            return Ok(Vec::new());
        }
        let s = self.size;
        let scale = (s as f32 / r.w as f32).min(s as f32 / r.h as f32);
        let (nw, nh) = (((r.w as f32 * scale) as i32).max(1), ((r.h as f32 * scale) as i32).max(1));
        let (px, py) = ((s - nw) / 2, (s - nh) / 2);
        let plane = (s * s) as usize;
        let mut input = vec![114.0f32 / 255.0; plane * 3];
        for y in 0..nh {
            let sy = r.y + ((y as f32 + 0.5) / scale) as i32;
            let sy = sy.min(r.bottom() - 1);
            for x in 0..nw {
                let sx = (r.x + ((x as f32 + 0.5) / scale) as i32).min(r.right() - 1);
                let (cr, cg, cb) = rgb(f.at(sx, sy));
                let i = ((y + py) * s + x + px) as usize;
                input[i] = cr as f32 / 255.0;
                input[plane + i] = cg as f32 / 255.0;
                input[2 * plane + i] = cb as f32 / 255.0;
            }
        }
        let shape = [1i64, 3, s as i64, s as i64];
        let api = self.api;
        // SAFETY: the tensor borrows `input`, which outlives the Run call; outputs are released.
        let raw: Vec<f32>;
        let dims: Vec<i64>;
        unsafe {
            let mut val = ptr::null_mut();
            status(
                api,
                (api.CreateTensorWithDataAsOrtValue)(
                    self.mem,
                    input.as_mut_ptr().cast(),
                    input.len() * 4,
                    shape.as_ptr(),
                    4,
                    ONNXTensorElementDataType::ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                    &mut val,
                ),
            )?;
            let in_names = [self.input.as_ptr()];
            let out_names = [self.output.as_ptr()];
            let mut out: *mut OrtValue = ptr::null_mut();
            let inputs = [val as *const OrtValue];
            let res = status(
                api,
                (api.Run)(
                    self.session,
                    ptr::null(),
                    in_names.as_ptr(),
                    inputs.as_ptr(),
                    1,
                    out_names.as_ptr(),
                    1,
                    &mut out,
                ),
            );
            (api.ReleaseValue)(val);
            res?;
            let mut info = ptr::null_mut();
            status(api, (api.GetTensorTypeAndShape)(out, &mut info))?;
            let mut n = 0usize;
            status(api, (api.GetDimensionsCount)(info, &mut n))?;
            let mut d = vec![0i64; n];
            status(api, (api.GetDimensions)(info, d.as_mut_ptr(), n))?;
            (api.ReleaseTensorTypeAndShapeInfo)(info);
            let count: i64 = d.iter().product();
            let mut p = ptr::null_mut();
            status(api, (api.GetTensorMutableData)(out, &mut p))?;
            raw = std::slice::from_raw_parts(p as *const f32, count as usize).to_vec();
            (api.ReleaseValue)(out);
            dims = d;
        }
        // YOLOv8 head: [1, 4 + classes, anchors]: cx, cy, w, h, then class scores.
        if dims.len() != 3 || dims[1] < 5 {
            return Err(format!("unexpected output shape {dims:?}"));
        }
        let (c, a) = (dims[1] as usize, dims[2] as usize);
        let mut cands: Vec<(Rect, f32)> = Vec::new();
        for i in 0..a {
            let mut score = 0.0f32;
            for k in 4..c {
                score = score.max(raw[k * a + i]);
            }
            if score < self.threshold {
                continue;
            }
            let (cx, cy, w, h) = (raw[i], raw[a + i], raw[2 * a + i], raw[3 * a + i]);
            let x0 = ((cx - w / 2.0 - px as f32) / scale) as i32 + r.x;
            let y0 = ((cy - h / 2.0 - py as f32) / scale) as i32 + r.y;
            let rect = Rect::new(x0, y0, (w / scale) as i32, (h / scale) as i32).clip_to(&r);
            if rect.w >= 4 && rect.h >= 4 {
                cands.push((rect, score));
            }
        }
        Ok(nms(cands, 0.5))
    }
}

/// Greedy non-maximum suppression.
pub fn nms(mut c: Vec<(Rect, f32)>, iou: f32) -> Vec<(Rect, f32)> {
    c.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut out: Vec<(Rect, f32)> = Vec::new();
    for x in c {
        if out.iter().all(|o| o.0.iou(&x.0) < iou) {
            out.push(x);
        }
    }
    out
}

impl IconDetector for Detector {
    fn detect(&mut self, f: &Frame, r: Rect) -> Result<Vec<Rect>, String> {
        Ok(self.run(f, r)?.into_iter().map(|x| x.0).collect())
    }
}

impl Drop for Detector {
    fn drop(&mut self) {
        // SAFETY: each pointer came from the API and is released once.
        unsafe {
            (self.api.ReleaseMemoryInfo)(self.mem);
            (self.api.ReleaseSession)(self.session);
            (self.api.ReleaseEnv)(self.env);
        }
    }
}

trait WideZ {
    fn encode_wide_z(&self) -> Vec<u16>;
}

impl WideZ for std::ffi::OsStr {
    fn encode_wide_z(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(std::iter::once(0)).collect()
    }
}
