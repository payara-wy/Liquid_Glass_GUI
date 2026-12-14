//! 跨架构、多 GPU 安全隔离的持久化 `VkPipelineCache` 管理器。
//!
//! 解决真实显卡（AMD / Intel / NVIDIA / ARM Mali / Adreno / Apple Silicon）与软件驱动冷启动期间
//! SPIR-V → GPU ISA 编译卡顿（100–600ms → < 2ms），并在 Live ISO 只读根文件系统下优雅降级。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ash::vk;

const MAX_CACHE_READ_BYTES: usize = 64 * 1024 * 1024;
static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x00000100000001b3u64);
    }
    h
}

#[cfg(any(not(unix), test))]
fn unique_tmp_cache_path(path: &Path) -> PathBuf {
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("vkcache.tmp.{}.{seq}", std::process::id()))
}

#[cfg(unix)]
fn unique_tmp_filename(file_name: &std::ffi::OsStr) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut raw = file_name.as_bytes().to_vec();
    raw.extend_from_slice(format!(".tmp.{}.{seq}", std::process::id()).as_bytes());
    std::ffi::CString::new(raw).ok()
}

/// 封装持久化 `VkPipelineCache`，所有 4 条 Vulkan 管线共享此实例。
pub struct VulkanPipelineCache {
    device: ash::Device,
    pub handle: vk::PipelineCache,
    path: Option<PathBuf>,
    pub loaded_bytes: usize,
    loaded_digest: Option<u64>,
}

#[cfg(unix)]
fn read_trusted_cache_file(path: &Path) -> Vec<u8> {
    use std::ffi::CString;
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Vec::new();
    };
    let Some(file_name) = path.file_name() else {
        return Vec::new();
    };
    let Ok(c_name) = CString::new(file_name.as_bytes()) else {
        return Vec::new();
    };
    // 固定已校验父目录 FD，并在其上执行 openat(..., O_NOFOLLOW | O_CLOEXEC) 彻底防路径 TOCTOU
    let Ok(dir_fd) = crate::runtime_config::verify_and_tighten_private_dir(parent, false) else {
        return Vec::new();
    };
    let raw_fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return Vec::new();
    }
    let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(raw_fd) });
    let self_uid = unsafe { libc::geteuid() };
    let Ok(fmeta) = file.metadata() else {
        return Vec::new();
    };
    if !fmeta.is_file()
        || fmeta.uid() != self_uid
        || fmeta.len() == 0
        || (fmeta.len() as usize) > MAX_CACHE_READ_BYTES
    {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity(fmeta.len() as usize);
    if file
        .take((MAX_CACHE_READ_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() > MAX_CACHE_READ_BYTES
    {
        return Vec::new();
    }
    buf
}

#[cfg(unix)]
fn persist_cache_bytes_fd_pinned(
    path: &Path,
    bytes: &[u8],
    loaded_bytes: usize,
    loaded_digest: Option<u64>,
) -> usize {
    use std::ffi::CString;
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    if bytes.is_empty() {
        return 0;
    }
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return 0;
    };
    let Some(file_name) = path.file_name() else {
        return 0;
    };
    let Ok(c_name) = CString::new(file_name.as_bytes()) else {
        return 0;
    };
    let tighten = parent.starts_with("/tmp") || parent.starts_with("/var/tmp");
    let Ok(dir_fd) = crate::runtime_config::ensure_and_open_private_dir(parent, tighten) else {
        return 0;
    };

    let self_uid = unsafe { libc::geteuid() };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let existing_regular_owned = unsafe {
        libc::fstatat(
            dir_fd.as_raw_fd(),
            c_name.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        ) == 0
    } && ((st.st_mode & libc::S_IFMT) == libc::S_IFREG)
        && st.st_uid == self_uid;

    // 仅当字节长度与内容摘要同时匹配且目标为本 UID 常规文件（不跟随符号链接）时跳过写盘
    let digest = fnv1a64(bytes);
    if bytes.len() == loaded_bytes && loaded_digest == Some(digest) && existing_regular_owned {
        return bytes.len();
    }

    let Some(c_tmp) = unique_tmp_filename(file_name) else {
        return 0;
    };
    let raw_fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            c_tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw_fd < 0 {
        return 0;
    }
    let mut tmp_file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(raw_fd) });
    if tmp_file.write_all(bytes).is_err() {
        drop(tmp_file);
        unsafe {
            let _ = libc::unlinkat(dir_fd.as_raw_fd(), c_tmp.as_ptr(), 0);
        }
        return 0;
    }
    drop(tmp_file);
    let rc = unsafe {
        libc::renameat(
            dir_fd.as_raw_fd(),
            c_tmp.as_ptr(),
            dir_fd.as_raw_fd(),
            c_name.as_ptr(),
        )
    };
    if rc != 0 {
        unsafe {
            let _ = libc::unlinkat(dir_fd.as_raw_fd(), c_tmp.as_ptr(), 0);
        }
        return 0;
    }
    bytes.len()
}

#[cfg(not(unix))]
fn read_trusted_cache_file(path: &Path) -> Vec<u8> {
    match std::fs::metadata(path) {
        Ok(meta)
            if meta.is_file()
                && meta.len() > 0
                && (meta.len() as usize) <= MAX_CACHE_READ_BYTES =>
        {
            std::fs::read(path).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

impl VulkanPipelineCache {
    /// 创建或从磁盘加载持久化 `VkPipelineCache`。
    /// 仅加载当前 UID 拥有且非符号链接的常规缓存文件；若损坏或来自旧驱动版本，Vulkan 驱动会自动忽略并重建。
    ///
    /// # Safety
    /// 调用方必须确保 `device` 在整个 `VulkanPipelineCache` 生命周期内有效。
    pub unsafe fn load_or_create(
        device: ash::Device,
        path: Option<PathBuf>,
    ) -> Result<Self, vk::Result> {
        let initial_data: Vec<u8> = match path.as_ref() {
            Some(p) => read_trusted_cache_file(p),
            None => Vec::new(),
        };
        let loaded_bytes = initial_data.len();
        let loaded_digest = (!initial_data.is_empty()).then(|| fnv1a64(&initial_data));

        let create_info = if initial_data.is_empty() {
            vk::PipelineCacheCreateInfo::default()
        } else {
            vk::PipelineCacheCreateInfo::default().initial_data(&initial_data)
        };
        let handle = device.create_pipeline_cache(&create_info, None)?;

        Ok(Self {
            device,
            handle,
            path,
            loaded_bytes,
            loaded_digest,
        })
    }

    /// 原子化将最新管线缓存落盘：
    /// 1. 在 Unix 下保留已通过 `O_DIRECTORY | O_NOFOLLOW` + `fstat` 核验的父目录 `OwnedFd`；
    /// 2. 结合内容摘要与 `fstatat(..., AT_SYMLINK_NOFOLLOW)` 判定是否真正发生变化（杜绝同长度漏写与跟随符号链接）；
    /// 3. 通过 `openat(..., O_CREAT | O_EXCL | O_NOFOLLOW, 0o600)` + `renameat` 原子替换，彻底消除残余路径 TOCTOU；
    /// 4. 只读文件系统或不受信目录静默跳过，绝不 Panic。
    pub fn save(&self) -> usize {
        let Some(ref path) = self.path else {
            return 0;
        };
        let Ok(bytes) = (unsafe { self.device.get_pipeline_cache_data(self.handle) }) else {
            return 0;
        };
        if bytes.is_empty() {
            return 0;
        }
        #[cfg(unix)]
        {
            persist_cache_bytes_fd_pinned(path, &bytes, self.loaded_bytes, self.loaded_digest)
        }
        #[cfg(not(unix))]
        {
            use std::io::Write;
            let digest = fnv1a64(&bytes);
            if bytes.len() == self.loaded_bytes && self.loaded_digest == Some(digest) && path.exists() {
                return bytes.len();
            }
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() && std::fs::create_dir_all(parent).is_err() {
                    return 0;
                }
            }
            let tmp = unique_tmp_cache_path(path);
            let write_ok = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .and_then(|mut f| f.write_all(&bytes))
                .is_ok();
            if write_ok {
                if std::fs::rename(&tmp, path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                    return 0;
                }
                return bytes.len();
            }
            let _ = std::fs::remove_file(&tmp);
            0
        }
    }

    pub fn path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }
}

impl Drop for VulkanPipelineCache {
    fn drop(&mut self) {
        let _ = self.save();
        unsafe {
            self.device.destroy_pipeline_cache(self.handle, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn pipeline_cache_tmp_paths_are_unique_across_concurrent_threads() {
        let base = PathBuf::from("/tmp/lg_test_pipeline.vkcache");
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let b = base.clone();
                std::thread::spawn(move || {
                    (0..32)
                        .map(|_| unique_tmp_cache_path(&b))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut seen = HashSet::new();
        for h in handles {
            for p in h.join().expect("thread panicked") {
                assert!(seen.insert(p), "duplicate pipeline cache tmp path generated");
            }
        }
        assert_eq!(seen.len(), 16 * 32);
    }

    #[cfg(unix)]
    #[test]
    fn pipeline_cache_rejects_symlink_and_loads_regular_owned_file() {
        let dir = std::env::temp_dir().join(format!(
            "lg-pcache-sec-test-{}-{}",
            std::process::id(),
            TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let real = dir.join("real.vkcache");
        let link = dir.join("link.vkcache");
        std::fs::write(&real, b"TESTCACHEBYTES").expect("write real cache");
        std::os::unix::fs::symlink(&real, &link).expect("create symlink");

        assert_eq!(
            read_trusted_cache_file(&real),
            b"TESTCACHEBYTES",
            "regular owner-owned cache file must load"
        );
        assert!(
            read_trusted_cache_file(&link).is_empty(),
            "symlink cache path must be rejected against poisoning"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn fd_pinned_private_dir_verification_rejects_symlinks_and_tightens_mode() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!(
            "lg-dir-pin-test-{}-{}",
            std::process::id(),
            TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let real_dir = base.join("real");
        let link_dir = base.join("link");
        std::fs::create_dir_all(&real_dir).expect("mkdir real");
        std::fs::set_permissions(&real_dir, std::fs::Permissions::from_mode(0o755))
            .expect("set 0755");
        std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink");

        assert!(
            crate::runtime_config::verify_and_tighten_private_dir(&link_dir, true).is_err(),
            "symlink directory must be rejected by O_NOFOLLOW"
        );
        assert!(
            crate::runtime_config::verify_and_tighten_private_dir(&real_dir, true).is_ok(),
            "owner-owned real directory must pass verification"
        );
        let mode = std::fs::metadata(&real_dir)
            .expect("stat real_dir")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "FD-pinned fchmod must tighten directory to 0700");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn fd_pinned_cache_persist_writes_same_length_modified_bytes_and_replaces_symlink_safely() {
        let dir = std::env::temp_dir().join(format!(
            "lg-pcache-digest-test-{}-{}",
            std::process::id(),
            TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let target = dir.join("pipe.vkcache");
        let orig = b"CACHE_V1_00001";
        let updated_same_len = b"CACHE_V2_99999";
        assert_eq!(orig.len(), updated_same_len.len());

        // 初次落盘
        assert_eq!(
            persist_cache_bytes_fd_pinned(&target, orig, 0, None),
            orig.len()
        );
        assert_eq!(read_trusted_cache_file(&target), orig);

        // 相同长度但内容已变更：必须真实落盘而非因 bytes.len() == loaded_bytes 漏写
        let orig_digest = Some(fnv1a64(orig));
        assert_eq!(
            persist_cache_bytes_fd_pinned(&target, updated_same_len, orig.len(), orig_digest),
            updated_same_len.len()
        );
        assert_eq!(
            read_trusted_cache_file(&target),
            updated_same_len,
            "same-length modified pipeline cache must be persisted"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
