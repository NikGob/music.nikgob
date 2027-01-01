//! The runtime and the models: what they are, where they come from, and
//! their download on first use into the app's data folder (`models/`),
//! resumed after an interruption and checked by SHA-256 before use.
//!
//! Every file is pinned to one revision (a model's commit, a wheel's
//! version), so what is checked is what was measured.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use crate::Error;

/// Safety margin kept free on disk in addition to a model download's size.
pub const DOWNLOAD_DISK_RESERVE_BYTES: u64 = 256 * 1024 * 1024;
/// Minimum age before an abandoned `.part` or `.tmp` file inside an incomplete
/// model directory is removed by [`Catalog::cleanup_stale`].
const STALE_PART_AGE: Duration = Duration::from_secs(60 * 60);

/// Returns free disk bytes available to the current user on the volume holding
/// `path`, walking up to the nearest existing ancestor when `path` does not
/// yet exist. Returns `None` on platforms where the caller performs the check.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn available_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }

    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    let wide: Vec<u16> = probe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail = 0u64;
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 path and `free_avail` is
    // a valid writable `u64` out-parameter.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_avail)
}

#[cfg(not(windows))]
pub fn available_space(_path: &Path) -> Option<u64> {
    None
}

/// Validates that `avail` free bytes cover `needed + reserve`, returning an
/// explicit [`Error::Download`] if disk headroom is insufficient.
pub fn check_disk_headroom_for(
    avail: Option<u64>,
    needed: u64,
    reserve: u64,
) -> Result<(), Error> {
    if let Some(free) = avail {
        let required = needed.saturating_add(reserve);
        if free < required {
            return Err(Error::Download(format!(
                "insufficient disk space: need {} MiB free, have {} MiB",
                required.div_ceil(1 << 20),
                free / (1 << 20)
            )));
        }
    }
    Ok(())
}

/// A downloadable part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum ModelId {
    /// ONNX Runtime with DirectML (the CPU build on Linux).
    Runtime,
    /// MDX-Net vocal separation.
    Separator,
    /// The multilingual aligner (MMS, romanised letters).
    AlignerMms,
    /// The Russian aligner.
    AlignerRu,
    /// The Japanese aligner.
    AlignerJa,
    /// The English aligner.
    AlignerEn,
    /// Whisper large-v3-turbo, recognition from scratch.
    Whisper,
    /// Mel-Band RoFormer vocal separation (deep mode).
    SeparatorDeep,
    /// GigaAM-v3 CTC, a second Russian aligner (deep mode).
    AlignerRuDeep,
    /// MMS-300m forced aligner fine-tuned on singing (Tune Studio), a
    /// second aligner for English (and romanised letters; deep mode).
    AlignerSung,
    /// Discogs-EffNet, the neural sound model of the recommendations: not a
    /// part of the lyrics.
    SoundEffnet,
}

/// One file of a part.
#[derive(Clone, Copy, Debug)]
pub struct FileSpec {
    /// Its name in the part's folder.
    pub name: &'static str,
    pub url: &'static str,
    /// Bytes of the download.
    pub size: u64,
    pub sha256: &'static str,
    /// The download is a zip (a wheel): only these members are kept, under
    /// their file names.
    pub extract: &'static [&'static str],
}

#[derive(Clone, Copy, Debug)]
pub struct ModelSpec {
    pub id: ModelId,
    /// Its folder under `models/`.
    pub dir: &'static str,
    pub files: &'static [FileSpec],
}

impl ModelSpec {
    /// Bytes to download.
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

const HF: &str = "https://huggingface.co";

macro_rules! hf {
    ($repo:literal, $rev:literal, $path:literal) => {
        concat!("https://huggingface.co/", $repo, "/resolve/", $rev, "/", $path)
    };
}

/// The Windows build with DirectML (an amd64 wheel: x86_64 Windows only).
#[cfg(all(windows, target_arch = "x86_64"))]
pub const RUNTIME: ModelSpec = ModelSpec {
    id: ModelId::Runtime,
    dir: "runtime-1.24.4",
    files: &[FileSpec {
        name: "onnxruntime_directml-1.24.4.whl",
        url: "https://files.pythonhosted.org/packages/88/ea/33814eb0ec96775eda4c1d30b0d86e91d7d2cd0d84c66d3915aef0e06fa3/onnxruntime_directml-1.24.4-cp312-cp312-win_amd64.whl",
        size: 25_111_930,
        sha256: "f2ecb68b7b7b259d2ef3112ae760149f9b5a1e7c0fbb73d539da6250a648a614",
        extract: &[
            "onnxruntime/capi/onnxruntime.dll",
            "onnxruntime/capi/onnxruntime_providers_shared.dll",
            "onnxruntime/capi/DirectML.dll",
        ],
    }],
};

/// ONNX Runtime has a build here: Windows (DirectML) and Linux, both on
/// x86_64. Elsewhere (Linux on ARM, a Raspberry Pi, Android, macOS) there is
/// no runtime to download, so no model is offered or downloaded and what
/// needs one is not available.
pub const RUNTIME_AVAILABLE: bool = cfg!(all(target_arch = "x86_64", any(windows, target_os = "linux")));

/// The same version's CPU build: DirectML is Windows' own, and the wheel's
/// manylinux library needs nothing past glibc and libstdc++.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const RUNTIME: ModelSpec = ModelSpec {
    id: ModelId::Runtime,
    dir: "runtime-1.24.4",
    files: &[FileSpec {
        name: "onnxruntime-1.24.4.whl",
        url: "https://files.pythonhosted.org/packages/6d/ab/5b68110e0460d73fad814d5bd11c7b1ddcce5c37b10177eb264d6a36e331/onnxruntime-1.24.4-cp312-cp312-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        size: 17_244_912,
        sha256: "0d640eb9f3782689b55cfa715094474cd5662f2f137be6a6f847a594b6e9705c",
        extract: &[
            "onnxruntime/capi/libonnxruntime.so.1.24.4",
            "onnxruntime/capi/libonnxruntime_providers_shared.so",
        ],
    }],
};

/// No build for this machine ([`RUNTIME_AVAILABLE`]): nothing to download,
/// never the x86_64 wheel.
#[cfg(not(all(target_arch = "x86_64", any(windows, target_os = "linux"))))]
pub const RUNTIME: ModelSpec = ModelSpec {
    id: ModelId::Runtime,
    dir: "runtime-1.24.4",
    files: &[],
};

pub const SEPARATOR: ModelSpec = ModelSpec {
    id: ModelId::Separator,
    dir: "kim-vocal-2",
    files: &[FileSpec {
        name: "Kim_Vocal_2.onnx",
        url: hf!("seanghay/uvr_models", "6f4fc0cfb0717c9033ffed12471a53008f145b20", "Kim_Vocal_2.onnx"),
        size: 66_759_214,
        sha256: "ce74ef3b6a6024ce44211a07be9cf8bc6d87728cc852a68ab34eb8e58cde9c8b",
        extract: &[],
    }],
};

pub const ALIGNER_MMS: ModelSpec = ModelSpec {
    id: ModelId::AlignerMms,
    dir: "mms-300m-forced-aligner",
    files: &[
        FileSpec {
            name: "model_int8.onnx",
            url: hf!("onnx-community/mms-300m-1130-forced-aligner-ONNX", "2100fb247d8e43962eef24491597fbeb8b469531", "onnx/model_int8.onnx"),
            size: 317_341_664,
            sha256: "2eb5c3d2f6db2ef476aa7a7e1e5800145973e9064eb5292b1b9b8ada1207712a",
            extract: &[],
        },
        FileSpec {
            name: "vocab.json",
            url: hf!("onnx-community/mms-300m-1130-forced-aligner-ONNX", "2100fb247d8e43962eef24491597fbeb8b469531", "vocab.json"),
            size: 351,
            sha256: "0ff83fc9d044537f7c72d92db15b04917f1e50cada799957963bca61e4305971",
            extract: &[],
        },
    ],
};

pub const ALIGNER_RU: ModelSpec = ModelSpec {
    id: ModelId::AlignerRu,
    dir: "xlsr-53-russian",
    files: &[
        FileSpec {
            name: "model_int8.onnx",
            url: hf!("onnx-community/wav2vec2-large-xlsr-53-russian-ONNX", "df5ba1d9e0f9a34c44eec437b441f4ae43c842eb", "onnx/model_int8.onnx"),
            size: 317_349_889,
            sha256: "cbdb8961f4eea83fce782311e3ab6d6581aeceeb8caefa44518a9e73ed35d18a",
            extract: &[],
        },
        FileSpec {
            name: "vocab.json",
            url: hf!("onnx-community/wav2vec2-large-xlsr-53-russian-ONNX", "df5ba1d9e0f9a34c44eec437b441f4ae43c842eb", "vocab.json"),
            size: 468,
            sha256: "94af9bc439fe8a64657b1898505fe2bd1a78e2ef8ad24b7dbdc3c6f921cf0953",
            extract: &[],
        },
    ],
};

pub const ALIGNER_JA: ModelSpec = ModelSpec {
    id: ModelId::AlignerJa,
    dir: "xlsr-53-japanese",
    files: &[
        FileSpec {
            name: "model_int8.onnx",
            url: hf!("XDcobra/wav2vec2-large-xlsr-53-japanese-ONNX", "271aa2cdc012897c9a1b8c950754313832c42fc6", "onnx/model_int8.onnx"),
            size: 357_380_616,
            sha256: "da171cee54c5d69cdb344a35a736c334c155da088a5f15465c2586444003e504",
            extract: &[],
        },
        FileSpec {
            name: "vocab.json",
            url: hf!("XDcobra/wav2vec2-large-xlsr-53-japanese-ONNX", "271aa2cdc012897c9a1b8c950754313832c42fc6", "vocab.json"),
            size: 33_983,
            sha256: "da4da0b5b483881895923eef12a3079605c225ec3b5ed6cb523cf14d363e0d29",
            extract: &[],
        },
    ],
};

pub const ALIGNER_EN: ModelSpec = ModelSpec {
    id: ModelId::AlignerEn,
    dir: "wav2vec2-960h-english",
    files: &[
        FileSpec {
            name: "model_int8.onnx",
            url: hf!("linandrea/wav2vec2-large-960h-lv60-self-onnx", "20eaa6d7ea9cd7abb5460b4a697010ca3562377d", "onnx/model_quantized.onnx"),
            size: 355_006_955,
            sha256: "7c8f4b674d2130375f82fd7d5dcc407d86efcfe8d782c000e9bda526bfa0d818",
            extract: &[],
        },
        FileSpec {
            name: "vocab.json",
            url: hf!("linandrea/wav2vec2-large-960h-lv60-self-onnx", "20eaa6d7ea9cd7abb5460b4a697010ca3562377d", "vocab.json"),
            size: 358,
            sha256: "4178db26b3c7570f6a47f14ac6a1c7b32950b8c2800fb097287e53776934f1c5",
            extract: &[],
        },
    ],
};

pub const WHISPER: ModelSpec = ModelSpec {
    id: ModelId::Whisper,
    dir: "whisper-large-v3-turbo",
    files: &[
        FileSpec {
            name: "encoder_model_int8.onnx",
            url: hf!("onnx-community/whisper-large-v3-turbo_timestamped", "b3f77bf9a8c4d5ea3415827033d1ffea7955fd9a", "onnx/encoder_model_int8.onnx"),
            size: 644_883_258,
            sha256: "3cb43fe7c779110a2f33635fbe24d0db175720834215cb1e4dcc51d4786af156",
            extract: &[],
        },
        FileSpec {
            name: "decoder_model_merged_int8.onnx",
            url: hf!("onnx-community/whisper-large-v3-turbo_timestamped", "b3f77bf9a8c4d5ea3415827033d1ffea7955fd9a", "onnx/decoder_model_merged_int8.onnx"),
            size: 439_997_434,
            sha256: "b4ab1c92a9bcf8c8fdc49deacb57ac51b707d5248bc7868af42371b896c3ae52",
            extract: &[],
        },
        FileSpec {
            name: "tokenizer.json",
            url: hf!("onnx-community/whisper-large-v3-turbo_timestamped", "b3f77bf9a8c4d5ea3415827033d1ffea7955fd9a", "tokenizer.json"),
            size: 2_480_645,
            sha256: "b3c8202bbf06d8ee4232c5984baa563784ac4737e2e7fdc42fa180200d3cfcdb",
            extract: &[],
        },
    ],
};

pub const SEPARATOR_DEEP: ModelSpec = ModelSpec {
    id: ModelId::SeparatorDeep,
    dir: "mel-roformer-kim",
    files: &[FileSpec {
        // fp16 weights, fp32 compute: right on DirectML and on the CPU
        // (the fp16-compute export gives a wrong voice on DirectML, the
        // int8 one a wrong voice there and slowly).
        name: "mel-roformer.fp16.onnx",
        url: hf!("audiojs/mel-roformer", "c1aba02c00a0bee852d6754fe6ede8164f90a4b3", "mel-roformer.fp16.onnx"),
        size: 464_050_097,
        sha256: "adcbbb826f12453fbb86652b503242d565a9c81cdef1bca2fe0e54752eba91ef",
        extract: &[],
    }],
};

pub const ALIGNER_RU_DEEP: ModelSpec = ModelSpec {
    id: ModelId::AlignerRuDeep,
    dir: "gigaam-v3-ctc",
    files: &[
        FileSpec {
            name: "model_int8.onnx",
            url: hf!("istupakov/gigaam-v3-onnx", "322c3b29492673eb7d0b434bfa9dfb8653e34d02", "v3_ctc.int8.onnx"),
            size: 224_721_181,
            sha256: "ceb61454e2e1a2dec5872cbac1de0fe0a4271d1148f6b26b5bda53ff30a12acd",
            extract: &[],
        },
        FileSpec {
            name: "vocab.txt",
            url: hf!("istupakov/gigaam-v3-onnx", "322c3b29492673eb7d0b434bfa9dfb8653e34d02", "v3_vocab.txt"),
            size: 198,
            sha256: "a9143c30844d3c0bee3e9e927e4084774eb1b9eeaafc473b2c4521e4911a7c07",
            extract: &[],
        },
    ],
};

pub const ALIGNER_SUNG: ModelSpec = ModelSpec {
    id: ModelId::AlignerSung,
    dir: "tunestudio-aligner",
    files: &[
        FileSpec {
            name: "aligner.onnx",
            url: hf!("tuneperfect/tunestudio-aligner", "3564dc1bf90f62ce479b93be173a772d6ca8a279", "aligner.onnx"),
            size: 1_262_284_621,
            sha256: "597a1d775df8f7fe3c94310568751ef9253645b4d8cdf21bb7a3da1ab80225a1",
            extract: &[],
        },
        FileSpec {
            name: "vocab.json",
            url: hf!("tuneperfect/tunestudio-aligner", "3564dc1bf90f62ce479b93be173a772d6ca8a279", "vocab.json"),
            size: 384,
            sha256: "7c08508d30f76c24863785b16bfa16477216848b3f1a3f90d5f3bb8c7e1920d1",
            extract: &[],
        },
    ],
};

/// Discogs-EffNet of the Music Technology Group (Universitat Pompeu Fabra),
/// the ONNX export with a dynamic batch that Essentia publishes
/// (https://essentia.upf.edu/models.html, «Discogs-EffNet»): input
/// `[n, 128, 96]` log-mel patches of 16 kHz audio, outputs the 400 Discogs
/// styles and the 1280-wide embedding. Licensed CC BY-NC-SA 4.0 by MTG
/// (https://essentia.upf.edu/models/LICENSE); downloaded by the user's
/// choice in Settings, never bundled.
pub const SOUND_EFFNET: ModelSpec = ModelSpec {
    id: ModelId::SoundEffnet,
    dir: "discogs-effnet",
    files: &[FileSpec {
        name: "discogs-effnet-bsdynamic-1.onnx",
        url: "https://essentia.upf.edu/models/feature-extractors/discogs-effnet/discogs-effnet-bsdynamic-1.onnx",
        size: 18_027_718,
        sha256: "a280825b334797cf677939db8cd5762c0392aedd0ca6415dbc1cd083f045e43c",
        extract: &[],
    }],
};

pub const ALL: [ModelSpec; 11] = [RUNTIME, SEPARATOR, ALIGNER_MMS, ALIGNER_RU, ALIGNER_JA, ALIGNER_EN, WHISPER, SEPARATOR_DEEP, ALIGNER_RU_DEEP, ALIGNER_SUNG, SOUND_EFFNET];

impl ModelId {
    pub fn spec(self) -> ModelSpec {
        ALL.into_iter().find(|s| s.id == self).expect("every id has a spec")
    }

    /// The model file of a part (its first file).
    pub fn model_file(self) -> &'static str {
        self.spec().files[0].name
    }

    /// A part only deep mode uses.
    pub fn deep(self) -> bool {
        matches!(self, Self::SeparatorDeep | Self::AlignerRuDeep | Self::AlignerSung)
    }
}

/// What is on disk of a part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelState {
    Missing,
    /// Bytes downloaded so far (an interrupted download).
    Partial(u64),
    Ready,
}

/// The `models/` folder.
#[derive(Clone, Debug)]
pub struct Catalog {
    dir: PathBuf,
}

/// Marks a part as complete and checked.
const READY: &str = ".ready";

impl Catalog {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A part's folder.
    pub fn path(&self, id: ModelId) -> PathBuf {
        self.dir.join(id.spec().dir)
    }

    /// A file of a part.
    pub fn file(&self, id: ModelId, name: &str) -> PathBuf {
        self.path(id).join(name)
    }

    pub fn state(&self, id: ModelId) -> ModelState {
        let dir = self.path(id);
        if dir.join(READY).exists() {
            return ModelState::Ready;
        }
        let got: u64 = id
            .spec()
            .files
            .iter()
            .map(|f| fs::metadata(dir.join(f.name)).or_else(|_| fs::metadata(part_path(&dir, f.name))).map_or(0, |m| m.len()))
            .sum();
        if got == 0 { ModelState::Missing } else { ModelState::Partial(got) }
    }

    pub fn ready(&self, id: ModelId) -> bool {
        self.state(id) == ModelState::Ready
    }

    /// Bytes a part takes on disk.
    pub fn disk_size(&self, id: ModelId) -> u64 {
        fs::read_dir(self.path(id))
            .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum())
            .unwrap_or(0)
    }

    /// Deletes a part.
    pub fn remove(&self, id: ModelId) -> Result<(), Error> {
        let dir = self.path(id);
        if dir.exists() {
            fs::remove_dir_all(dir)?;
        }
        Ok(())
    }

    /// Checks whether the volume hosting `models/` has enough free space for
    /// `needed` bytes plus [`DOWNLOAD_DISK_RESERVE_BYTES`].
    pub fn check_disk_headroom(&self, needed: u64) -> Result<(), Error> {
        check_disk_headroom_for(available_space(&self.dir), needed, DOWNLOAD_DISK_RESERVE_BYTES)
    }

    /// Removes obsolete `runtime-*` directories (not matching [`RUNTIME`]) and
    /// abandoned `.part`/`.tmp` leftovers from `models/`. Returns the number of
    /// entries removed.
    pub fn cleanup_stale(&self) -> usize {
        self.cleanup_stale_with_age(STALE_PART_AGE)
    }

    /// Like [`Self::cleanup_stale`], with a caller-specified minimum age for
    /// `.part`/`.tmp` files in incomplete (non-`.ready`) directories.
    pub fn cleanup_stale_with_age(&self, min_part_age: Duration) -> usize {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let now = SystemTime::now();
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if name.starts_with("runtime-") && name.as_ref() != RUNTIME.dir {
                    if fs::remove_dir_all(&path).is_ok() {
                        log::info!("align: removed obsolete runtime directory {name}");
                        removed += 1;
                    }
                    continue;
                }
                let is_ready = path.join(READY).exists();
                let Ok(sub_entries) = fs::read_dir(&path) else {
                    continue;
                };
                for sub in sub_entries.flatten() {
                    let sub_path = sub.path();
                    let sub_name = sub.file_name();
                    let sub_name = sub_name.to_string_lossy();
                    if !(sub_name.ends_with(".part") || sub_name.ends_with(".tmp")) {
                        continue;
                    }
                    let stale = if is_ready {
                        true
                    } else {
                        is_older_than(&sub_path, now, min_part_age)
                    };
                    if stale && fs::remove_file(&sub_path).is_ok() {
                        removed += 1;
                    }
                }
                if !is_ready
                    && fs::read_dir(&path)
                        .map(|mut rd| rd.next().is_none())
                        .unwrap_or(false)
                {
                    let _ = fs::remove_dir(&path);
                }
            } else if ft.is_file()
                && (name.ends_with(".part") || name.ends_with(".tmp"))
                && is_older_than(&path, now, min_part_age)
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
        removed
    }

    /// Downloads what a part lacks. `progress(done, total)` is called as
    /// bytes come; returning false stops (what came stays for a resume).
    pub fn download(&self, id: ModelId, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), Error> {
        if !RUNTIME_AVAILABLE {
            return Err(Error::Unavailable("ONNX Runtime has no build for this machine".into()));
        }
        let spec = id.spec();
        let dir = self.path(id);
        if dir.join(READY).exists() {
            return Ok(());
        }
        let needed: u64 = spec
            .files
            .iter()
            .map(|f| {
                let done = if f.extract.is_empty() {
                    dir.join(f.name).exists()
                } else {
                    f.extract.iter().all(|m| dir.join(member_name(m)).exists())
                };
                if done {
                    0
                } else {
                    let have = fs::metadata(part_path(&dir, f.name)).map_or(0, |m| m.len());
                    let rem = f.size.saturating_sub(have);
                    if f.extract.is_empty() {
                        rem
                    } else {
                        rem.saturating_add(f.size.saturating_mul(2))
                    }
                }
            })
            .sum();
        if needed > 0 {
            self.check_disk_headroom(needed)?;
        }
        fs::create_dir_all(&dir)?;
        let total = spec.size();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(None)
            .user_agent("nikgob-music")
            .build()
            .map_err(|e| Error::Download(e.to_string()))?;
        let mut before = 0;
        for f in spec.files {
            let done = |dir: &Path| {
                if f.extract.is_empty() { dir.join(f.name).exists() } else { f.extract.iter().all(|m| dir.join(member_name(m)).exists()) }
            };
            if !done(&dir) {
                let part = part_path(&dir, f.name);
                fetch(&client, f, &part, &mut |got| progress(before + got, total))?;
                check(&part, f)?;
                if f.extract.is_empty() {
                    fs::rename(&part, dir.join(f.name))?;
                } else {
                    unzip(&part, &dir, f.extract)?;
                    fs::remove_file(&part)?;
                }
            }
            before += f.size;
            if !progress(before, total) {
                return Err(Error::Stopped);
            }
        }
        fs::write(dir.join(READY), b"")?;
        Ok(())
    }
}

fn is_older_than(path: &Path, now: SystemTime, min_age: Duration) -> bool {
    if min_age.is_zero() {
        return true;
    }
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| now.duration_since(mtime).ok())
        .is_some_and(|age| age >= min_age)
}

fn part_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.part"))
}

fn member_name(member: &str) -> &str {
    member.rsplit('/').next().unwrap_or(member)
}

/// Downloads `f` into `part`, going on from what it already has.
fn fetch(client: &reqwest::blocking::Client, f: &FileSpec, part: &Path, progress: &mut dyn FnMut(u64) -> bool) -> Result<(), Error> {
    fetch_with_backoff(client, f.url, f.name, f.size, part, Duration::from_secs(2), progress)
}

fn fetch_with_backoff(
    client: &reqwest::blocking::Client,
    url: &str,
    name: &str,
    expected_size: u64,
    part: &Path,
    retry_base: Duration,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<(), Error> {
    enum StepErr {
        Stopped,
        Oversized,
        Retryable(Error),
    }

    const MAX_TRIES: u32 = 5;
    let mut tries = 0u32;
    loop {
        let have = fs::metadata(part).map_or(0, |m| m.len());
        if have > expected_size {
            let _ = fs::remove_file(part);
            return Err(Error::Download(format!("{name} is larger than expected")));
        }
        if have == expected_size {
            return Ok(());
        }
        let mut req = client.get(url);
        if have > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let result = (|| -> Result<(), StepErr> {
            let mut resp = req
                .send()
                .map_err(|e| StepErr::Retryable(Error::Download(e.to_string())))?;
            let status = resp.status();
            let append = status == reqwest::StatusCode::PARTIAL_CONTENT;
            if !status.is_success() {
                return Err(StepErr::Retryable(Error::Download(format!(
                    "{} answered {status}",
                    host(url)
                ))));
            }
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(append)
                .write(true)
                .truncate(!append)
                .open(part)
                .map_err(|e| StepErr::Retryable(Error::Io(e)))?;
            let mut got = if append { have } else { 0 };
            let mut buf = vec![0u8; 1 << 16];
            loop {
                let n = resp
                    .read(&mut buf)
                    .map_err(|e| StepErr::Retryable(Error::Download(e.to_string())))?;
                if n == 0 {
                    break;
                }
                got = got.saturating_add(n as u64);
                if got > expected_size {
                    drop(file);
                    let _ = fs::remove_file(part);
                    return Err(StepErr::Oversized);
                }
                file.write_all(&buf[..n])
                    .map_err(|e| StepErr::Retryable(Error::Io(e)))?;
                if !progress(got) {
                    return Err(StepErr::Stopped);
                }
            }
            file.flush().map_err(|e| StepErr::Retryable(Error::Io(e)))?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                let after = fs::metadata(part).map_or(0, |m| m.len());
                if after > expected_size {
                    let _ = fs::remove_file(part);
                    return Err(Error::Download(format!("{name} is larger than expected")));
                }
                if after == expected_size {
                    return Ok(());
                }
                // Server closed cleanly with fewer than expected bytes (e.g.
                // truncated 200 or empty/short 206): count as a failed try so
                // we cannot infinite-loop without progress.
                tries += 1;
                if tries > MAX_TRIES {
                    return Err(Error::Download(format!(
                        "{name} ended early ({after} of {expected_size} bytes)"
                    )));
                }
                log::info!(
                    "align: download of {name} ended early ({after}/{expected_size} bytes), retrying"
                );
                if !retry_base.is_zero() {
                    std::thread::sleep(retry_base * tries);
                }
            }
            Err(StepErr::Stopped) => return Err(Error::Stopped),
            Err(StepErr::Oversized) => {
                return Err(Error::Download(format!("{name} is larger than expected")));
            }
            Err(StepErr::Retryable(e)) => {
                // Dropped connections are common on long downloads: go on
                // from where it stopped, a few times.
                tries += 1;
                if tries > MAX_TRIES {
                    return Err(e);
                }
                log::info!("align: download of {name} interrupted ({e}), resuming");
                if !retry_base.is_zero() {
                    std::thread::sleep(retry_base * tries);
                }
            }
        }
    }
}

fn host(url: &str) -> &str {
    url.split('/').nth(2).unwrap_or(url)
}

/// Checks a whole download against its hash (a bad one is deleted).
fn check(part: &Path, f: &FileSpec) -> Result<(), Error> {
    let mut file = fs::File::open(part)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != f.sha256 {
        drop(file);
        let _ = fs::remove_file(part);
        return Err(Error::Download(format!("{} is damaged (SHA-256 {got})", f.name)));
    }
    Ok(())
}

fn unzip(zip_path: &Path, dir: &Path, members: &[&str]) -> Result<(), Error> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip_path)?).map_err(|e| Error::Download(e.to_string()))?;
    for m in members {
        let mut entry = zip.by_name(m).map_err(|e| Error::Download(format!("{m}: {e}")))?;
        let tmp = dir.join(format!("{}.tmp", member_name(m)));
        let mut out = fs::File::create(&tmp)?;
        std::io::copy(&mut entry, &mut out)?;
        drop(out);
        fs::rename(&tmp, dir.join(member_name(m)))?;
    }
    Ok(())
}

#[allow(dead_code)]
fn _hf() -> &'static str {
    HF
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_are_pinned_and_named() {
        for s in ALL {
            assert!(!s.files.is_empty() || (s.id == ModelId::Runtime && !RUNTIME_AVAILABLE));
            for f in s.files {
                assert_eq!(f.sha256.len(), 64, "{}", f.name);
                assert!(!f.url.contains("/resolve/main/"), "{} is not pinned", f.url);
                assert!(f.size > 0);
            }
        }
        assert_eq!(member_name("onnxruntime/capi/onnxruntime.dll"), "onnxruntime.dll");
        assert!(WHISPER.size() > 1_000_000_000);
    }

    #[test]
    fn every_aligner_has_its_folder_model_and_letters() {
        let dirs: std::collections::HashSet<&str> = ALL.iter().map(|s| s.dir).collect();
        assert_eq!(dirs.len(), ALL.len(), "two parts share a folder");
        for id in [ModelId::AlignerMms, ModelId::AlignerRu, ModelId::AlignerJa, ModelId::AlignerEn] {
            let names: Vec<&str> = id.spec().files.iter().map(|f| f.name).collect();
            assert_eq!(names, ["model_int8.onnx", "vocab.json"], "{id:?}");
        }
        // The English aligner: wav2vec2 large 960h (lv60, self-training).
        assert!(ALIGNER_EN.files[0].url.contains("wav2vec2-large-960h-lv60-self"));
        assert!(ALIGNER_EN.size() < 360_000_000);
    }

    #[test]
    fn a_missing_part_is_missing_and_a_partial_one_counts_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::new(dir.path());
        assert_eq!(c.state(ModelId::Separator), ModelState::Missing);
        fs::create_dir_all(c.path(ModelId::Separator)).unwrap();
        fs::write(part_path(&c.path(ModelId::Separator), "Kim_Vocal_2.onnx"), [0u8; 10]).unwrap();
        assert_eq!(c.state(ModelId::Separator), ModelState::Partial(10));
        fs::write(c.path(ModelId::Separator).join(READY), b"").unwrap();
        assert!(c.ready(ModelId::Separator));
        c.remove(ModelId::Separator).unwrap();
        assert_eq!(c.state(ModelId::Separator), ModelState::Missing);
    }

    #[test]
    fn without_a_runtime_build_nothing_is_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::new(dir.path());
        if RUNTIME_AVAILABLE {
            assert!(!RUNTIME.files.is_empty());
        } else {
            assert!(RUNTIME.files.is_empty(), "never another machine's wheel");
            assert!(matches!(c.download(ModelId::Runtime, &mut |_, _| true), Err(Error::Unavailable(_))));
            assert!(matches!(c.download(ModelId::SoundEffnet, &mut |_, _| true), Err(Error::Unavailable(_))));
            assert!(!c.ready(ModelId::Runtime));
        }
        // An x86_64 wheel is only ever the runtime of an x86_64 build, and
        // Windows' own only of Windows.
        for f in RUNTIME.files {
            assert!(!(f.url.contains("x86_64") || f.url.contains("amd64")) || cfg!(target_arch = "x86_64"), "{}", f.url);
            assert!(!f.url.contains("win_amd64") || cfg!(windows), "{}", f.url);
        }
        assert_eq!(RUNTIME_AVAILABLE, cfg!(any(all(windows, target_arch = "x86_64"), all(target_os = "linux", target_arch = "x86_64"))));
    }

    #[test]
    fn a_damaged_download_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.part");
        fs::write(&p, b"hello").unwrap();
        let f = FileSpec { name: "x", url: "https://example.invalid/x", size: 5, sha256: "00", extract: &[] };
        assert!(matches!(check(&p, &f), Err(Error::Download(_))));
        assert!(!p.exists());
        let good = FileSpec { sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824", ..f };
        fs::write(&p, b"hello").unwrap();
        check(&p, &good).unwrap();
    }

    #[test]
    fn cleanup_stale_removes_old_runtimes_and_abandoned_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::new(dir.path());

        // Obsolete runtime folder is removed, current RUNTIME.dir is preserved.
        let old_rt = dir.path().join("runtime-1.20.0");
        let cur_rt = dir.path().join(RUNTIME.dir);
        fs::create_dir_all(&old_rt).unwrap();
        fs::write(old_rt.join("onnxruntime.dll"), b"old").unwrap();
        fs::create_dir_all(&cur_rt).unwrap();
        fs::write(cur_rt.join(READY), b"").unwrap();
        fs::write(cur_rt.join("leftover.tmp"), b"junk").unwrap();

        // Incomplete model with a fresh `.part` stays intact when min_age > 0,
        // and is reclaimed once stale (min_age == 0).
        let inc = c.path(ModelId::Separator);
        fs::create_dir_all(&inc).unwrap();
        let part = part_path(&inc, "Kim_Vocal_2.onnx");
        fs::write(&part, b"partial").unwrap();

        let removed_first = c.cleanup_stale_with_age(Duration::from_secs(3600));
        assert_eq!(removed_first, 2); // old_rt + leftover.tmp inside .ready cur_rt
        assert!(!old_rt.exists());
        assert!(cur_rt.exists());
        assert!(!cur_rt.join("leftover.tmp").exists());
        assert!(part.exists(), "fresh .part in non-ready dir must be preserved");

        let removed_second = c.cleanup_stale_with_age(Duration::ZERO);
        assert_eq!(removed_second, 1);
        assert!(!part.exists());
        assert!(!inc.exists(), "empty incomplete dir should be pruned");
    }

    #[test]
    fn check_disk_headroom_rejects_insufficient_space() {
        assert!(check_disk_headroom_for(None, 500 << 20, DOWNLOAD_DISK_RESERVE_BYTES).is_ok());
        assert!(check_disk_headroom_for(Some(1024 << 20), 500 << 20, 256 << 20).is_ok());
        let err = check_disk_headroom_for(Some(300 << 20), 500 << 20, 256 << 20).unwrap_err();
        assert!(matches!(err, Error::Download(ref m) if m.contains("insufficient disk space")), "{err}");
    }

    fn spawn_fixed_http_server(
        responses: Vec<Vec<u8>>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>, std::thread::JoinHandle<()>) {
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            for resp in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.read(&mut buf);
                hits_bg.fetch_add(1, Ordering::Relaxed);
                let _ = stream.write_all(&resp);
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}/model.bin"), hits, handle)
    }

    #[test]
    fn fetch_bounds_retries_on_truncated_200_and_empty_206() {
        use std::sync::atomic::Ordering;

        let dir = tempfile::tempdir().unwrap();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        // 1. Truncated 200 every time: must terminate after 6 attempts (1 + 5 retries).
        let trunc_resp = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc".to_vec();
        let (url, hits, handle) = spawn_fixed_http_server(vec![trunc_resp; 6]);
        let part = dir.path().join("trunc.part");
        let err = fetch_with_backoff(&client, &url, "trunc.bin", 10, &part, Duration::ZERO, &mut |_| true)
            .unwrap_err();
        handle.join().unwrap();
        assert!(matches!(err, Error::Download(ref m) if m.contains("ended early")), "{err}");
        assert_eq!(hits.load(Ordering::Relaxed), 6);

        // 2. Empty 206 after existing partial bytes: must terminate without looping.
        let part2 = dir.path().join("empty206.part");
        fs::write(&part2, b"abcd").unwrap();
        let empty_206 = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (url2, hits2, handle2) = spawn_fixed_http_server(vec![empty_206; 6]);
        let err2 = fetch_with_backoff(&client, &url2, "empty206.bin", 10, &part2, Duration::ZERO, &mut |_| true)
            .unwrap_err();
        handle2.join().unwrap();
        assert!(matches!(err2, Error::Download(ref m) if m.contains("ended early")), "{err2}");
        assert_eq!(hits2.load(Ordering::Relaxed), 6);
    }

    #[test]
    fn fetch_rejects_oversized_response_while_streaming() {
        use std::sync::atomic::Ordering;

        let dir = tempfile::tempdir().unwrap();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        let body = vec![b'x'; 200_000];
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        resp.extend_from_slice(&body);
        let (url, hits, handle) = spawn_fixed_http_server(vec![resp]);
        let part = dir.path().join("oversize.part");
        let err = fetch_with_backoff(&client, &url, "oversize.bin", 10, &part, Duration::ZERO, &mut |_| true)
            .unwrap_err();
        handle.join().unwrap();
        assert!(matches!(err, Error::Download(ref m) if m.contains("larger than expected")), "{err}");
        assert_eq!(hits.load(Ordering::Relaxed), 1, "oversized response must not retry");
        assert!(!part.exists(), "oversized .part must be removed");
    }
}
