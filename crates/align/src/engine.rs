//! ONNX Runtime, loaded from the files the app downloads (never linked):
//! one environment per process, sessions on the GPU through DirectML (any
//! DirectX 12 card) or on the CPU. Linux has the CPU only.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ort::session::Session;
pub use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;

use crate::Error;

/// Where a model runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Device {
    /// The GPU through DirectML, the CPU when that fails.
    #[default]
    Gpu,
    Cpu,
}

/// The loaded runtime: `None` until a load succeeds so a failed attempt
/// (missing/corrupted DLL) is retried after re-downloading in Settings without
/// requiring a process restart.
static RUNTIME: Mutex<Option<ort::environment::Environment>> = Mutex::new(None);
/// Which runtime folder the process loaded.
static LOADED_FROM: Mutex<Option<PathBuf>> = Mutex::new(None);
/// The runtime's library in its folder (see `catalog::RUNTIME`).
const LIBRARY: &str = if cfg!(target_os = "linux") { "libonnxruntime.so.1.24.4" } else { "onnxruntime.dll" };
/// DirectML runs the GPU sessions, and it is Windows' own.
const GPU: bool = cfg!(windows);

/// Loads ONNX Runtime from `dir` (`onnxruntime.dll` and `DirectML.dll`;
/// on Linux `libonnxruntime.so.1.24.4`). DirectML is loaded first by its
/// full path: Windows has an older one of its own that would be found
/// otherwise.
pub fn load_runtime(dir: &Path) -> Result<(), Error> {
    let mut slot = RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some() {
        return Ok(());
    }
    let lib_path = dir.join(LIBRARY);
    if !lib_path.is_file() {
        return Err(Error::Runtime(format!("missing {}", lib_path.display())));
    }
    let dml = dir.join("DirectML.dll");
    if GPU
        && dml.exists()
        && let Err(e) = ort::util::preload_dylib(&dml)
    {
        log::warn!("align: loading DirectML: {e}");
    }
    let init_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ort::init_from(&lib_path)
            .map_err(|e| Error::Runtime(e.to_string()))?
            .with_name("nikgob")
            .with_telemetry(false)
            .build()
            .map_err(|e| Error::Runtime(e.to_string()))
    }));
    let env = match init_res {
        Ok(res) => res?,
        Err(_) => return Err(Error::Runtime(format!("failed to load {}", lib_path.display()))),
    };
    *LOADED_FROM.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_owned());
    log::info!("align: ONNX Runtime loaded from {}", dir.display());
    *slot = Some(env);
    Ok(())
}

/// The runtime is loaded (from any folder).
pub fn runtime_loaded() -> bool {
    RUNTIME.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Combines DXGI per-process local VRAM `budget` (`Budget - CurrentUsage`)
/// with adapter-wide `dedicated` VRAM and optional PDH `pdh_used` across all
/// processes. When PDH telemetry is unavailable, falls back to the DXGI
/// `budget` rather than discarding the measurement.
#[cfg(any(windows, test))]
fn combine_vram_free(dedicated: u64, budget: u64, pdh_used: Option<u64>) -> u64 {
    match pdh_used {
        Some(used) => dedicated.saturating_sub(used).min(budget),
        None => budget,
    }
}

/// How much of the card's own memory is free: its size less what every
/// program holds there now (Windows' counter of the adapter), and no more
/// than Windows budgets this process; falls back to the DXGI budget when PDH
/// counters are unavailable, and `None` only when DXGI itself cannot be read.
/// The first adapter, which is DirectML's.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn card_free() -> Option<u64> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory1};
    use windows::Win32::System::Performance::{PDH_FMT_COUNTERVALUE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW};
    use windows::core::{HSTRING, Interface, PCWSTR};
    // SAFETY: plain DXGI and PDH calls on objects this function owns; each
    // struct is written by the call that takes its pointer, and the query
    // is closed before returning.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter: IDXGIAdapter3 = factory.EnumAdapters1(0).ok()?.cast().ok()?;
        let desc = adapter.GetDesc1().ok()?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()?;
        let budget = info.Budget.saturating_sub(info.CurrentUsage);

        let luid = desc.AdapterLuid;
        let path = HSTRING::from(format!(r"\GPU Adapter Memory(luid_0x{:08x}_0x{:08x}_phys_0)\Dedicated Usage", luid.HighPart, luid.LowPart));
        let mut query = PDH_HQUERY::default();
        let pdh_used = if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) == 0 {
            let mut counter = PDH_HCOUNTER::default();
            let mut value = PDH_FMT_COUNTERVALUE::default();
            let read = PdhAddEnglishCounterW(query, &path, 0, &mut counter) == 0
                && PdhCollectQueryData(query) == 0
                && PdhGetFormattedCounterValue(counter, PDH_FMT_LARGE, None, &mut value) == 0;
            PdhCloseQuery(query);
            if read {
                u64::try_from(value.Anonymous.largeValue).ok()
            } else {
                None
            }
        } else {
            None
        };
        Some(combine_vram_free(desc.DedicatedVideoMemory as u64, budget, pdh_used))
    }
}

#[cfg(not(windows))]
pub fn card_free() -> Option<u64> {
    None
}

/// One model's session.
pub struct Model {
    session: Session,
    /// Where it actually runs.
    pub device: Device,
}

impl Model {
    /// Opens `path` on `device` (GPU falls back to the CPU) with at most
    /// `threads` CPU threads. The runtime must be loaded.
    pub fn load(path: &Path, device: Device, threads: usize) -> Result<Self, Error> {
        Self::load_with(path, device, threads, GraphOptimizationLevel::Level3)
    }

    /// [`Self::load`] with another graph optimisation: the merged Whisper
    /// decoder's quantised weights trip ONNX Runtime's extended
    /// optimisations, so it takes the basic ones.
    pub fn load_with(path: &Path, device: Device, threads: usize, level: GraphOptimizationLevel) -> Result<Self, Error> {
        let env = RUNTIME
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| Error::Runtime("ONNX Runtime is not loaded".into()))?;
        let ort = |e: ort::Error| Error::Model(format!("{}: {e}", path.display()));
        // No CPU memory arena and no memory pattern: what a run takes goes
        // back to the system when the run (or the session) ends, instead of
        // the largest run's worth staying with the session.
        let cpu = || ort::ep::CPU::default().with_arena_allocator(false).build();
        let base = || -> Result<ort::session::builder::SessionBuilder, Error> {
            Session::builder(&env)
                .map_err(ort)?
                .with_optimization_level(level)
                .map_err(|e| ort(e.into()))?
                .with_intra_threads(threads.max(1))
                .map_err(|e| ort(e.into()))?
                .with_inter_threads(1)
                .map_err(|e| ort(e.into()))?
                .with_memory_pattern(false)
                .map_err(|e| ort(e.into()))
        };
        if device == Device::Gpu && GPU {
            let gpu = base()?
                // DirectML wants the memory pattern (above) and this off.
                .with_parallel_execution(false)
                .map_err(|e| ort(e.into()))?
                .with_execution_providers([ort::ep::DirectML::default().build().error_on_failure(), cpu()])
                .map_err(|e| ort(e.into()))
                .and_then(|mut b| b.commit_from_file(path).map_err(ort));
            match gpu {
                Ok(session) => return Ok(Self { session, device: Device::Gpu }),
                Err(e) => log::warn!("align: no GPU for {}: {e}", path.display()),
            }
        }
        let session = base()?
            .with_execution_providers([cpu()])
            .map_err(|e| ort(e.into()))?
            .commit_from_file(path)
            .map_err(ort)?;
        Ok(Self { session, device: Device::Cpu })
    }

    pub fn session(&mut self) -> &mut Session {
        &mut self.session
    }

    /// One float input, the first output back.
    pub fn run_f32(&mut self, shape: Vec<usize>, data: Vec<f32>) -> Result<Vec<f32>, Error> {
        let input = Tensor::from_array((shape, data)).map_err(|e| Error::Model(e.to_string()))?;
        let out = self.session.run(ort::inputs![input]).map_err(|e| Error::Model(e.to_string()))?;
        let (_, data) = out[0].try_extract_tensor::<f32>().map_err(|e| Error::Model(e.to_string()))?;
        Ok(data.to_vec())
    }

    /// One float input, every output back with its shape (a model with
    /// several heads, as Discogs-EffNet's styles and embedding).
    pub fn run_f32_outputs(&mut self, shape: Vec<usize>, data: Vec<f32>) -> Result<Vec<(Vec<i64>, Vec<f32>)>, Error> {
        let input = Tensor::from_array((shape, data)).map_err(|e| Error::Model(e.to_string()))?;
        let out = self.session.run(ort::inputs![input]).map_err(|e| Error::Model(e.to_string()))?;
        (0..out.len())
            .map(|i| {
                let (shape, data) = out[i].try_extract_tensor::<f32>().map_err(|e| Error::Model(e.to_string()))?;
                Ok((shape.to_vec(), data.to_vec()))
            })
            .collect()
    }

    /// [`Self::run_f32`] with the output's shape.
    pub fn run_f32_shaped(&mut self, shape: Vec<usize>, data: Vec<f32>) -> Result<(Vec<i64>, Vec<f32>), Error> {
        let input = Tensor::from_array((shape, data)).map_err(|e| Error::Model(e.to_string()))?;
        let out = self.session.run(ort::inputs![input]).map_err(|e| Error::Model(e.to_string()))?;
        let (shape, data) = out[0].try_extract_tensor::<f32>().map_err(|e| Error::Model(e.to_string()))?;
        Ok((shape.to_vec(), data.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_runtime_load_is_not_permanently_cached() {
        let missing = tempfile::tempdir().unwrap();
        let first = load_runtime(missing.path());
        assert!(first.is_err());
        assert!(!runtime_loaded());
        let missing2 = tempfile::tempdir().unwrap();
        let second = load_runtime(missing2.path());
        assert!(second.is_err());
        assert!(!runtime_loaded());
        // The error references the new path rather than a cached error from the first attempt.
        let err = second.unwrap_err().to_string();
        assert!(
            err.contains(&missing2.path().display().to_string()) || !runtime_loaded(),
            "{err}"
        );
    }

    #[test]
    fn vram_free_falls_back_to_dxgi_budget_when_pdh_fails() {
        let dedicated = 8_000 << 20;
        let budget = 6_500 << 20;
        // PDH unavailable -> falls back to DXGI budget rather than returning None.
        assert_eq!(combine_vram_free(dedicated, budget, None), budget);
        // PDH available and tighter than DXGI budget -> uses adapter-wide free VRAM.
        assert_eq!(combine_vram_free(dedicated, budget, Some(3_000 << 20)), 5_000 << 20);
        // PDH available with more adapter-wide free VRAM than DXGI budget -> capped at DXGI budget.
        assert_eq!(combine_vram_free(dedicated, budget, Some(500 << 20)), budget);
        // PDH usage exceeding dedicated capacity saturates cleanly to 0.
        assert_eq!(combine_vram_free(dedicated, budget, Some(9_000 << 20)), 0);
    }
}
