use std::os::unix::io::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::time::Instant;

use harness_glass_protocol::server::{z_glass_shell_v1, z_glass_surface_v1};
use harness_glass_protocol::unpack_rgba8;
use memmap2::Mmap;
use smithay_liquid_glass::{
    expanded_glass_damage, GlassDroplet, GlassInstance, GlassMaterial, GlassMorphBlob, GlassStyle,
    GlassSurfaceState, PendingGlassPanel, PhysicalRect, SweepWaveParams,
};
use wayland_protocols::wp::linux_dmabuf::zv1::server::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_server::backend::{ClientData, ClientId, DisconnectReason, ObjectId};
use wayland_server::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region, wl_seat,
    wl_shm, wl_shm_pool, wl_surface,
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, ListeningSocket, New,
    Resource, WEnum,
};

use crate::dmabuf::{
    drm_fourcc_to_vk_format, DmaBufBufferData, DmaBufPlane, ADVERTISED_DMABUF_FORMATS,
};

/// Wayland 客户端缓冲区与挂起队列硬上限（统一对齐 Vulkan `maxImageDimension2D` 8192 上限，防 OOM DoS 与每帧 resize 震荡；
/// 同时设立「单客户端隔离配额 + 全局总上限」双层机制，防止单个异常客户端耗尽全局配额误杀或饿死其他正常客户端）
pub const MAX_BUFFER_DIM: usize = 8_192;
const MAX_SHM_POOL_SIZE: usize = 256 * 1024 * 1024;
const MAX_TOTAL_SHM_BYTES: usize = 512 * 1024 * 1024;
const MAX_ACTIVE_SHM_POOLS: usize = 64;
const MAX_CLIENT_SHM_BYTES: usize = 320 * 1024 * 1024;
const MAX_CLIENT_SHM_POOLS: usize = 16;
const MAX_POOLED_PIXEL_BUF_BYTES: usize = 64 * 1024 * 1024;
const MAX_BOUND_OUTPUTS: usize = 64;
const MAX_CLIENT_BOUND_OUTPUTS: usize = 16;
const MAX_BOUND_INPUT_DEVICES: usize = 64;
const MAX_CLIENT_BOUND_INPUT_DEVICES: usize = 16;
const MAX_PENDING_DAMAGE_RECTS: usize = 64;
const MAX_PENDING_CALLBACKS: usize = 64;
const MAX_CLIENT_FRAME_CALLBACKS: usize = 32;
const MAX_GLOBAL_FRAME_CALLBACKS: usize = 128;
const MAX_DMABUF_PLANES: usize = 4;
const MAX_CLIENT_DMABUF_PARAMS: usize = 32;
const MAX_GLOBAL_DMABUF_PARAMS: usize = 128;
const MAX_CLIENT_DMABUF_BUFFERS: usize = 32;
const MAX_GLOBAL_DMABUF_BUFFERS: usize = 128;
const MAX_CLIENT_DMABUF_FDS: usize = 64;
const MAX_GLOBAL_DMABUF_FDS: usize = 256;

#[inline]
fn lock_or_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------- 严格 POSIX 异步信号安全 SHM SIGBUS 守卫（零 TLS / 零锁信号路径 + MAP_FAILED 死循环防护） ----------

const SIGBUS_TABLE_SIZE: usize = 256;

struct SigbusSlot {
    /// `0` = 空闲；`usize::MAX` = 正在注册但尚未布防；其余非零值 = 已布防的映射起始地址
    base: AtomicUsize,
    end: AtomicUsize,
    tripped: AtomicBool,
}

impl SigbusSlot {
    const fn new() -> Self {
        Self {
            base: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
            tripped: AtomicBool::new(false),
        }
    }
}

/// 全局静态 BSS 无锁原子槽位表：
/// 1. 信号处理器 `shm_sigbus_handler` 仅访问静态原子变量与直接系统调用（`mmap`/`sigaction`/`raise`/`_exit`），
///    彻底避免在信号上下文调用非异步信号安全的 Rust `LocalKey::try_with` 或任何锁/分配器；
/// 2. 进程内不同 `Mmap` 虚拟地址区间互不重叠，同一 `ShmPoolData` 又有 `Mutex` 互斥读取，
///    因此 `[base, end)` 在全进程所有在途读取中严格唯一；
/// 3. 极端并发（>256 线程同时读 SHM）时，普通用户态线程通过 `SIGBUS_SLOT_WAIT` 条件变量短时等待空闲槽位，
///    绝不误杀健康 SHM 池（且信号处理器永不接触该条件变量/互斥锁）。
static SIGBUS_SLOTS: [SigbusSlot; SIGBUS_TABLE_SIZE] = [const { SigbusSlot::new() }; SIGBUS_TABLE_SIZE];
static SIGBUS_SLOT_WAIT: std::sync::LazyLock<(Mutex<usize>, std::sync::Condvar)> =
    std::sync::LazyLock::new(|| (Mutex::new(0), std::sync::Condvar::new()));
static SIGBUS_INIT: Once = Once::new();

extern "C" fn shm_sigbus_handler(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    _ucontext: *mut libc::c_void,
) {
    let fault_addr = if info.is_null() {
        0
    } else {
        unsafe { (*info).si_addr() as usize }
    };
    if fault_addr != 0 {
        for slot in &SIGBUS_SLOTS {
            let base = slot.base.load(Ordering::Acquire);
            if base == 0 || base == usize::MAX {
                continue;
            }
            let end = slot.end.load(Ordering::Acquire);
            if fault_addr >= base && fault_addr < end {
                slot.tripped.store(true, Ordering::Release);
                // 以匿名只读零页原地覆盖被截断的映射区间；必须严格检查 MAP_FAILED！
                let mapped = unsafe {
                    libc::mmap(
                        base as *mut libc::c_void,
                        end - base,
                        libc::PROT_READ,
                        libc::MAP_PRIVATE | libc::MAP_FIXED | libc::MAP_ANONYMOUS,
                        -1,
                        0,
                    )
                };
                if mapped != libc::MAP_FAILED {
                    return;
                }
                // 若系统内存耗尽或 vm.max_map_count 达上限导致 mmap 失败，绝不可直接返回（会重执访存陷入 100% CPU 死循环），
                // 立即转入默认致命信号终止流程。
                break;
            }
        }
    }
    // 非 SHM 映射区触发的真实 SIGBUS 或 mmap(MAP_FIXED) 恢复失败：恢复默认处理器并终止，绝不死循环或掩盖缺陷
    unsafe {
        let mut dfl: libc::sigaction = std::mem::zeroed();
        dfl.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut dfl.sa_mask);
        libc::sigaction(sig, &dfl, std::ptr::null_mut());
        libc::raise(sig);
        libc::_exit(128 + sig);
    }
}

fn ensure_sigbus_handler_installed() {
    SIGBUS_INIT.call_once(|| unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = shm_sigbus_handler as *const () as usize;
        sa.sa_flags = libc::SA_SIGINFO;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGBUS, &sa, std::ptr::null_mut());
    });
}

fn page_aligned_len(len: usize) -> usize {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as usize;
    let rem = len % page;
    if rem == 0 {
        len.max(page)
    } else {
        len.saturating_add(page - rem)
    }
}

#[inline]
fn try_claim_sigbus_slot(start: usize, end: usize) -> Option<usize> {
    for (idx, slot) in SIGBUS_SLOTS.iter().enumerate() {
        if slot
            .base
            .compare_exchange(0, usize::MAX, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            slot.tripped.store(false, Ordering::Relaxed);
            slot.end.store(end, Ordering::Relaxed);
            // Release 屏障确保 tripped/end 对信号处理器与所有线程可见后才正式布防 start
            slot.base.store(start, Ordering::Release);
            return Some(idx);
        }
    }
    None
}

fn acquire_sigbus_slot(start: usize, end: usize) -> usize {
    loop {
        if let Some(idx) = try_claim_sigbus_slot(start, end) {
            return idx;
        }
        // 仅在 256 个并发 SHM 拷贝槽位全满时加锁：锁内先复查空闲槽位再等待条件变量，彻底消除丢失唤醒窗口！
        let (lock, cvar) = &*SIGBUS_SLOT_WAIT;
        let guard = lock_or_recover(lock);
        if let Some(idx) = try_claim_sigbus_slot(start, end) {
            return idx;
        }
        let _ = cvar
            .wait_timeout(guard, std::time::Duration::from_millis(1))
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// 在异步信号安全 `SIGBUS` 守卫保护下读取共享内存切片；若客户端中途 `ftruncate` 截断导致 `SIGBUS`，返回 `Err(())` 而不终止合成器。
fn with_sigbus_guard<R>(base: *const u8, len: usize, f: impl FnOnce() -> R) -> Result<R, ()> {
    ensure_sigbus_handler_installed();
    let start = base as usize;
    if start == 0 || start == usize::MAX || len == 0 {
        return Err(());
    }
    let end = start.saturating_add(page_aligned_len(len));
    let slot_idx = acquire_sigbus_slot(start, end);

    struct SigbusSlotRelease(usize);
    impl Drop for SigbusSlotRelease {
        fn drop(&mut self) {
            let slot = &SIGBUS_SLOTS[self.0];
            // 严格三步释放协议：
            // 1) 先置 base = usize::MAX 解除信号处理器布防（但保持槽位独占，阻止其他线程抢占）；
            // 2) 清零 end 与 tripped；
            // 3) 最后以 Release 置 base = 0 归还槽位所有权，彻底杜绝并发线程刚抢占就被覆盖 end/tripped 的竞态！
            slot.base.store(usize::MAX, Ordering::Release);
            slot.end.store(0, Ordering::Relaxed);
            slot.tripped.store(false, Ordering::Relaxed);
            slot.base.store(0, Ordering::Release);
            let (lock, cvar) = &*SIGBUS_SLOT_WAIT;
            let mut gen = lock_or_recover(lock);
            *gen = gen.wrapping_add(1);
            cvar.notify_one();
        }
    }
    let _release = SigbusSlotRelease(slot_idx);

    let result = f();
    let tripped = SIGBUS_SLOTS[slot_idx].tripped.load(Ordering::Acquire);
    if tripped {
        Err(())
    } else {
        Ok(result)
    }
}

fn fd_file_len(fd: &OwnedFd) -> std::io::Result<usize> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), &mut st) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if st.st_size < 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "negative shm fd size",
        ));
    }
    usize::try_from(st.st_size).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "shm fd size overflow")
    })
}

fn fd_has_seal_shrink(fd: &OwnedFd) -> bool {
    let seals = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) };
    seals >= 0 && (seals & libc::F_SEAL_SHRINK) != 0
}

/// 每个 Wayland 客户端独立的上下文数据（承载按 `ClientId` 隔离的 SHM 与 DMA-BUF 配额，防止单客户端耗尽全局资源或 RLIMIT_NOFILE）
struct HarnessClientData {
    shm_quota: Arc<ShmQuota>,
    dmabuf_quota: Arc<DmaBufQuota>,
}

impl HarnessClientData {
    fn new() -> Self {
        Self {
            shm_quota: Arc::new(ShmQuota::new(MAX_CLIENT_SHM_POOLS, MAX_CLIENT_SHM_BYTES)),
            dmabuf_quota: Arc::new(DmaBufQuota::new(
                MAX_CLIENT_DMABUF_PARAMS,
                MAX_CLIENT_DMABUF_BUFFERS,
                MAX_CLIENT_DMABUF_FDS,
            )),
        }
    }
}

impl ClientData for HarnessClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// 双层 DMA-BUF 资源配额（单客户端 + 全局总上限），严格限制活跃 `zwp_linux_buffer_params_v1`、
/// 活跃 DMA-BUF `wl_buffer` 与合成器持有的 `OwnedFd` 总数，防止 `EMFILE`（FD 耗尽型 DoS）。
struct DmaBufQuota {
    max_params: usize,
    max_buffers: usize,
    max_fds: usize,
    active_params: AtomicUsize,
    active_buffers: AtomicUsize,
    active_fds: AtomicUsize,
}

impl Default for DmaBufQuota {
    fn default() -> Self {
        Self::new(
            MAX_GLOBAL_DMABUF_PARAMS,
            MAX_GLOBAL_DMABUF_BUFFERS,
            MAX_GLOBAL_DMABUF_FDS,
        )
    }
}

impl DmaBufQuota {
    fn new(max_params: usize, max_buffers: usize, max_fds: usize) -> Self {
        Self {
            max_params,
            max_buffers,
            max_fds,
            active_params: AtomicUsize::new(0),
            active_buffers: AtomicUsize::new(0),
            active_fds: AtomicUsize::new(0),
        }
    }

    fn try_inc(counter: &AtomicUsize, limit: usize, delta: usize) -> bool {
        if delta == 0 {
            return true;
        }
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            let Some(next) = cur.checked_add(delta) else {
                return false;
            };
            if next > limit {
                return false;
            }
            match counter.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(v) => cur = v,
            }
        }
    }

    fn try_acquire_param(&self) -> bool {
        Self::try_inc(&self.active_params, self.max_params, 1)
    }

    fn release_param(&self) {
        self.active_params.fetch_sub(1, Ordering::AcqRel);
    }

    fn try_acquire_buffer(&self) -> bool {
        Self::try_inc(&self.active_buffers, self.max_buffers, 1)
    }

    fn release_buffer(&self) {
        self.active_buffers.fetch_sub(1, Ordering::AcqRel);
    }

    fn try_acquire_fd(&self) -> bool {
        Self::try_inc(&self.active_fds, self.max_fds, 1)
    }

    fn release_fds(&self, count: usize) {
        if count > 0 {
            self.active_fds.fetch_sub(count, Ordering::AcqRel);
        }
    }
}

/// 绑定在 `WaylandBufferData::DmaBuf` 上的 RAII 配额租约：销毁 `wl_buffer` 或客户端断连时自动归还缓冲槽与 FD 计数
pub struct DmaBufBufferLease {
    global_quota: Option<Arc<DmaBufQuota>>,
    client_quota: Option<Arc<DmaBufQuota>>,
    fd_count: usize,
}

impl Drop for DmaBufBufferLease {
    fn drop(&mut self) {
        if let Some(gq) = self.global_quota.take() {
            gq.release_buffer();
            gq.release_fds(self.fd_count);
        }
        if let Some(cq) = self.client_quota.take() {
            cq.release_buffer();
            cq.release_fds(self.fd_count);
        }
    }
}

/// 可参数化的 `wl_shm_pool` 数量与映射字节配额（同时用于全局总上限与单客户端隔离上限，随 `ShmPoolData::drop` RAII 自动回收）
struct ShmQuota {
    max_pools: usize,
    max_bytes: usize,
    active_pools: AtomicUsize,
    total_bytes: AtomicUsize,
}

impl Default for ShmQuota {
    fn default() -> Self {
        Self::new(MAX_ACTIVE_SHM_POOLS, MAX_TOTAL_SHM_BYTES)
    }
}

impl ShmQuota {
    fn new(max_pools: usize, max_bytes: usize) -> Self {
        Self {
            max_pools,
            max_bytes,
            active_pools: AtomicUsize::new(0),
            total_bytes: AtomicUsize::new(0),
        }
    }

    fn try_acquire_pool(&self, bytes: usize) -> bool {
        if bytes == 0 || bytes > MAX_SHM_POOL_SIZE || bytes > self.max_bytes {
            return false;
        }
        // 先原子预占池数
        let mut pools = self.active_pools.load(Ordering::Acquire);
        loop {
            if pools >= self.max_pools {
                return false;
            }
            match self.active_pools.compare_exchange_weak(
                pools,
                pools + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(cur) => pools = cur,
            }
        }
        // 再原子预占总字节数
        let mut total = self.total_bytes.load(Ordering::Acquire);
        loop {
            let Some(next) = total.checked_add(bytes) else {
                self.active_pools.fetch_sub(1, Ordering::AcqRel);
                return false;
            };
            if next > self.max_bytes {
                self.active_pools.fetch_sub(1, Ordering::AcqRel);
                return false;
            }
            match self.total_bytes.compare_exchange_weak(
                total,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(cur) => total = cur,
            }
        }
    }

    fn try_grow(&self, delta: usize) -> bool {
        if delta == 0 {
            return true;
        }
        let mut total = self.total_bytes.load(Ordering::Acquire);
        loop {
            let Some(next) = total.checked_add(delta) else {
                return false;
            };
            if next > self.max_bytes {
                return false;
            }
            match self.total_bytes.compare_exchange_weak(
                total,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(cur) => total = cur,
            }
        }
    }

    fn release_bytes(&self, bytes: usize) {
        if bytes > 0 {
            self.total_bytes.fetch_sub(bytes, Ordering::AcqRel);
        }
    }

    fn release_pool(&self, bytes: usize) {
        self.release_bytes(bytes);
        self.active_pools.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 映射到合成器地址空间的 `wl_shm_pool` 共享内存（具备 `F_SEAL_SHRINK` 先序防 TOCTOU 校验、`SIGBUS` 截断防护与双层配额自动回收）
pub struct ShmPoolData {
    inner: Mutex<Option<ShmPoolInner>>,
    shm_resource: Option<wl_shm::WlShm>,
    global_quota: Option<Arc<ShmQuota>>,
    client_quota: Option<Arc<ShmQuota>>,
    reserved_bytes: AtomicUsize,
}

impl Drop for ShmPoolData {
    fn drop(&mut self) {
        let bytes = self.reserved_bytes.swap(0, Ordering::AcqRel);
        if let Some(q) = self.global_quota.take() {
            q.release_pool(bytes);
        }
        if let Some(cq) = self.client_quota.take() {
            cq.release_pool(bytes);
        }
    }
}

struct ShmPoolInner {
    fd: OwnedFd,
    mmap: Mmap,
    size: usize,
    sealed_shrink: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShmCopyError {
    InvalidBounds,
    TruncatedSigbus,
    OutOfMemory,
}

impl ShmPoolData {
    fn invalid(shm_resource: Option<wl_shm::WlShm>) -> Self {
        Self {
            inner: Mutex::new(None),
            shm_resource,
            global_quota: None,
            client_quota: None,
            reserved_bytes: AtomicUsize::new(0),
        }
    }

    #[cfg(test)]
    fn new(fd: OwnedFd, size: usize) -> std::io::Result<Self> {
        Self::new_with_shm(fd, size, None, None, None)
    }

    fn new_with_shm(
        fd: OwnedFd,
        size: usize,
        shm_resource: Option<wl_shm::WlShm>,
        global_quota: Option<Arc<ShmQuota>>,
        client_quota: Option<Arc<ShmQuota>>,
    ) -> std::io::Result<Self> {
        if size == 0 || size > MAX_SHM_POOL_SIZE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid wl_shm_pool size",
            ));
        }
        // 安全顺序（防 TOCTOU）：先检查单调不可逆的 F_SEAL_SHRINK，再检查 fstat 文件长度 >= size；
        // 若先查长度后查封印，恶意客户端可在间隙 ftruncate(0)+F_SEAL_SHRINK 绕过 SIGBUS 守卫！
        let sealed_shrink = fd_has_seal_shrink(&fd);
        let file_len = fd_file_len(&fd)?;
        if file_len < size {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("shm fd length {file_len} < requested pool size {size}"),
            ));
        }
        if let Some(ref cq) = client_quota {
            if !cq.try_acquire_pool(size) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "per-client wl_shm_pool quota exceeded",
                ));
            }
        }
        if let Some(ref gq) = global_quota {
            if !gq.try_acquire_pool(size) {
                if let Some(ref cq) = client_quota {
                    cq.release_pool(size);
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "global wl_shm_pool quota exceeded",
                ));
            }
        }
        let mmap = match unsafe { memmap2::MmapOptions::new().len(size).map(&fd) } {
            Ok(m) => m,
            Err(err) => {
                if let Some(gq) = global_quota {
                    gq.release_pool(size);
                }
                if let Some(cq) = client_quota {
                    cq.release_pool(size);
                }
                return Err(err);
            }
        };
        let track_bytes = global_quota.is_some() || client_quota.is_some();
        Ok(Self {
            inner: Mutex::new(Some(ShmPoolInner {
                fd,
                mmap,
                size,
                sealed_shrink,
            })),
            shm_resource,
            reserved_bytes: AtomicUsize::new(if track_bytes { size } else { 0 }),
            global_quota,
            client_quota,
        })
    }

    /// 按 Wayland 协议规范在对应的 `wl_shm` 对象上回报 `wl_shm::Error`（避免在 `wl_surface` 上误发 `wl_shm` 错误码导致枚举错乱）
    fn post_shm_error(&self, err: wl_shm::Error, msg: &str) {
        if let Some(shm) = &self.shm_resource {
            if shm.is_alive() {
                shm.post_error(err, msg);
                return;
            }
        }
        eprintln!("[harness-compositor] wl_shm error ({err:?}, shm resource already destroyed): {msg}");
    }

    /// 优先向 `wl_shm` 全局对象发送协议错误；若 `wl_shm` 已被客户端销毁，则兜底在 `wl_shm_pool` 上报错确保违规客户端断开
    fn post_shm_error_or_pool(
        &self,
        pool: &wl_shm_pool::WlShmPool,
        err: wl_shm::Error,
        msg: &str,
    ) {
        if let Some(shm) = &self.shm_resource {
            if shm.is_alive() {
                shm.post_error(err, msg);
                return;
            }
        }
        pool.post_error(err, msg);
    }

    fn logical_size(&self) -> usize {
        lock_or_recover(&self.inner)
            .as_ref()
            .map(|g| g.size.min(g.mmap.len()))
            .unwrap_or(0)
    }

    fn resize(&self, new_size: usize) -> Result<(), (wl_shm::Error, &'static str)> {
        let mut opt = lock_or_recover(&self.inner);
        let Some(guard) = opt.as_mut() else {
            return Err((wl_shm::Error::InvalidFd, "invalid shm pool"));
        };
        if new_size < guard.size || new_size > MAX_SHM_POOL_SIZE {
            return Err((
                wl_shm::Error::InvalidStride,
                "wl_shm_pool.resize cannot shrink or exceed max pool size",
            ));
        }
        let delta = new_size - guard.size;
        // 严格先查 F_SEAL_SHRINK 再查 fstat 文件长度（防 resize 间隙截断 + 封印绕过 SIGBUS 保护）
        let sealed_shrink = fd_has_seal_shrink(&guard.fd);
        let file_len = fd_file_len(&guard.fd)
            .map_err(|_| (wl_shm::Error::InvalidFd, "fstat failed during wl_shm_pool.resize"))?;
        if file_len < new_size {
            return Err((
                wl_shm::Error::InvalidFd,
                "backing fd smaller than requested wl_shm_pool.resize",
            ));
        }
        if let Some(ref cq) = self.client_quota {
            if !cq.try_grow(delta) {
                return Err((
                    wl_shm::Error::InvalidStride,
                    "wl_shm_pool.resize exceeds per-client SHM memory quota",
                ));
            }
        }
        if let Some(ref gq) = self.global_quota {
            if !gq.try_grow(delta) {
                if let Some(ref cq) = self.client_quota {
                    cq.release_bytes(delta);
                }
                return Err((
                    wl_shm::Error::InvalidStride,
                    "wl_shm_pool.resize exceeds global SHM memory quota",
                ));
            }
        }
        let new_map = match unsafe { memmap2::MmapOptions::new().len(new_size).map(&guard.fd) } {
            Ok(m) => m,
            Err(_) => {
                if let Some(ref gq) = self.global_quota {
                    gq.release_bytes(delta);
                }
                if let Some(ref cq) = self.client_quota {
                    cq.release_bytes(delta);
                }
                return Err((wl_shm::Error::InvalidFd, "mmap failed during wl_shm_pool.resize"));
            }
        };
        if self.global_quota.is_some() || self.client_quota.is_some() {
            self.reserved_bytes.fetch_add(delta, Ordering::AcqRel);
        }
        guard.size = new_size;
        guard.mmap = new_map;
        guard.sealed_shrink = sealed_shrink;
        Ok(())
    }

    fn copy_pixels_into(
        &self,
        offset: usize,
        stride: usize,
        width: usize,
        height: usize,
        mut out: Vec<u8>,
    ) -> Result<Vec<u8>, ShmCopyError> {
        if width == 0 || height == 0 || width > MAX_BUFFER_DIM || height > MAX_BUFFER_DIM {
            return Err(ShmCopyError::InvalidBounds);
        }
        let row_bytes = width.checked_mul(4).ok_or(ShmCopyError::InvalidBounds)?;
        if stride < row_bytes {
            return Err(ShmCopyError::InvalidBounds);
        }
        let total = row_bytes
            .checked_mul(height)
            .ok_or(ShmCopyError::InvalidBounds)?;
        let last_row_off = height
            .checked_sub(1)
            .and_then(|h| h.checked_mul(stride))
            .ok_or(ShmCopyError::InvalidBounds)?;
        let last_byte = offset
            .checked_add(last_row_off)
            .and_then(|v| v.checked_add(row_bytes))
            .ok_or(ShmCopyError::InvalidBounds)?;

        let mut opt = lock_or_recover(&self.inner);
        let Some(guard) = opt.as_ref() else {
            return Err(ShmCopyError::InvalidBounds);
        };
        let effective_len = guard.mmap.len().min(guard.size);
        if last_byte > effective_len {
            return Err(ShmCopyError::InvalidBounds);
        }

        out.clear();
        if out.capacity() < total {
            out.try_reserve_exact(total)
                .map_err(|_| ShmCopyError::OutOfMemory)?;
        }
        out.resize(total, 0);
        let mut do_copy = || {
            if stride == row_bytes {
                out.copy_from_slice(&guard.mmap[offset..offset + total]);
            } else {
                for y in 0..height {
                    let src_start = offset + y * stride;
                    let dst_start = y * row_bytes;
                    out[dst_start..dst_start + row_bytes]
                        .copy_from_slice(&guard.mmap[src_start..src_start + row_bytes]);
                }
            }
        };

        if guard.sealed_shrink {
            do_copy();
            Ok(out)
        } else {
            match with_sigbus_guard(guard.mmap.as_ptr(), guard.mmap.len(), do_copy) {
                Ok(()) => Ok(out),
                Err(()) => {
                    // 客户端在映射后截断了底层文件：永久废止该 SHM 池并返回错误而非崩溃合成器
                    *opt = None;
                    Err(ShmCopyError::TruncatedSigbus)
                }
            }
        }
    }
}

/// 可复用像素缓冲池（内存换流畅度：复用常规帧缓冲，同时限制单块缓存容量 <= 64 MiB 防止异常大帧常驻堆内存）
struct PixelBufferPool {
    spare: Vec<Vec<u8>>,
    max_entries: usize,
}

impl PixelBufferPool {
    fn new(max_entries: usize) -> Self {
        Self {
            spare: Vec::with_capacity(max_entries),
            max_entries,
        }
    }

    fn take(&mut self, capacity_hint: usize) -> Vec<u8> {
        self.spare
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(capacity_hint.min(MAX_POOLED_PIXEL_BUF_BYTES)))
    }

    fn recycle_arc(&mut self, arc: Arc<Vec<u8>>) {
        if self.spare.len() >= self.max_entries {
            return;
        }
        if let Ok(mut buf) = Arc::try_unwrap(arc) {
            if buf.capacity() <= MAX_POOLED_PIXEL_BUF_BYTES {
                buf.clear();
                self.spare.push(buf);
            }
        }
    }
}

pub struct ShmBufferData {
    pool: Arc<ShmPoolData>,
    offset: usize,
    width: u32,
    height: u32,
    stride: usize,
    format: wl_shm::Format,
}

/// 延迟释放零拷贝 DMA-BUF `wl_buffer` 的 RAII 句柄：
/// 仅当该缓冲区既已被新帧替换、且所有引用它的 Vulkan `FrameSlot` GPU Fence 均已完成时，才在 `Drop` 中向客户端发送 `wl_buffer.release()`，
/// 彻底根除 GPU 仍在采样显存时客户端覆写缓冲区的读写竞争！
pub struct DeferredWlBufferRelease {
    buffer: wl_buffer::WlBuffer,
}

impl DeferredWlBufferRelease {
    pub fn new(buffer: wl_buffer::WlBuffer) -> Self {
        Self { buffer }
    }
}

impl Drop for DeferredWlBufferRelease {
    fn drop(&mut self) {
        if self.buffer.is_alive() {
            self.buffer.release();
        }
    }
}

/// 统一的 Wayland `wl_buffer` 后端：同时支持零拷贝 `zwp_linux_dmabuf_v1` 与池化 `wl_shm` 回退
pub enum WaylandBufferData {
    Shm(ShmBufferData),
    DmaBuf {
        data: Arc<DmaBufBufferData>,
        _lease: DmaBufBufferLease,
    },
    Invalid,
}

/// `zwp_linux_buffer_params_v1` 临时参数收集状态（自带双层配额 RAII 回收，防 FD 耗尽 DoS）
pub struct DmaBufParamsState {
    planes: Mutex<Vec<DmaBufPlane>>,
    used: AtomicBool,
    global_quota: Option<Arc<DmaBufQuota>>,
    client_quota: Option<Arc<DmaBufQuota>>,
    param_reserved: AtomicBool,
    held_fds: AtomicUsize,
}

impl Default for DmaBufParamsState {
    fn default() -> Self {
        Self {
            planes: Mutex::new(Vec::new()),
            used: AtomicBool::new(false),
            global_quota: None,
            client_quota: None,
            param_reserved: AtomicBool::new(false),
            held_fds: AtomicUsize::new(0),
        }
    }
}

impl DmaBufParamsState {
    fn new_with_quota(global_quota: Arc<DmaBufQuota>, client_quota: Option<Arc<DmaBufQuota>>) -> Self {
        Self {
            planes: Mutex::new(Vec::new()),
            used: AtomicBool::new(false),
            global_quota: Some(global_quota),
            client_quota,
            param_reserved: AtomicBool::new(true),
            held_fds: AtomicUsize::new(0),
        }
    }

    fn invalid() -> Self {
        Self {
            planes: Mutex::new(Vec::new()),
            used: AtomicBool::new(true),
            global_quota: None,
            client_quota: None,
            param_reserved: AtomicBool::new(false),
            held_fds: AtomicUsize::new(0),
        }
    }

    fn try_reserve_fd(&self) -> bool {
        if let Some(ref cq) = self.client_quota {
            if !cq.try_acquire_fd() {
                return false;
            }
        }
        if let Some(ref gq) = self.global_quota {
            if !gq.try_acquire_fd() {
                if let Some(ref cq) = self.client_quota {
                    cq.release_fds(1);
                }
                return false;
            }
        }
        self.held_fds.fetch_add(1, Ordering::AcqRel);
        true
    }

    /// 丢弃尚未转移至 `wl_buffer` 的平面 FD 并立即归还 FD 配额（幂等）
    fn discard_unconsumed_planes(&self) {
        lock_or_recover(&self.planes).clear();
        let fds = self.held_fds.swap(0, Ordering::AcqRel);
        if fds > 0 {
            if let Some(ref gq) = self.global_quota {
                gq.release_fds(fds);
            }
            if let Some(ref cq) = self.client_quota {
                cq.release_fds(fds);
            }
        }
    }

    /// 将当前 params 持有的 FD 配额连同新申请的 buffer 槽位原子转移到 `DmaBufBufferLease`
    fn try_transfer_to_buffer_lease(&self, plane_count: usize) -> Option<DmaBufBufferLease> {
        if let Some(ref cq) = self.client_quota {
            if !cq.try_acquire_buffer() {
                return None;
            }
        }
        if let Some(ref gq) = self.global_quota {
            if !gq.try_acquire_buffer() {
                if let Some(ref cq) = self.client_quota {
                    cq.release_buffer();
                }
                return None;
            }
        }
        let held = self.held_fds.swap(0, Ordering::AcqRel);
        // 若校验逻辑丢弃或校验失败前有差额，归还多余 FD 计数，精确转移 plane_count
        if held > plane_count {
            let excess = held - plane_count;
            if let Some(ref gq) = self.global_quota {
                gq.release_fds(excess);
            }
            if let Some(ref cq) = self.client_quota {
                cq.release_fds(excess);
            }
        }
        let transferred_fds = held.min(plane_count);
        Some(DmaBufBufferLease {
            global_quota: self.global_quota.clone(),
            client_quota: self.client_quota.clone(),
            fd_count: transferred_fds,
        })
    }

    /// 幂等归还所有未释放的 params 槽位与 FD 计数（同时在 `Destroy` / `destroyed` / `Drop` 调用）
    fn release_all(&self) {
        self.discard_unconsumed_planes();
        if self.param_reserved.swap(false, Ordering::AcqRel) {
            if let Some(ref gq) = self.global_quota {
                gq.release_param();
            }
            if let Some(ref cq) = self.client_quota {
                cq.release_param();
            }
        }
    }
}

impl Drop for DmaBufParamsState {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// `wl_surface` 角色常量（互斥，防止同一表面同时扮演 Glass Overlay 与 Inner Content）
const SURFACE_ROLE_UNDERLAY: u8 = 0;
const SURFACE_ROLE_GLASS_OVERLAY: u8 = 1;
const SURFACE_ROLE_INNER_CONTENT: u8 = 2;

/// 绑定在 `wl_surface` 上的双缓冲状态：
/// - `SURFACE_ROLE_GLASS_OVERLAY`（经 `get_glass_surface` 绑定）：「玻璃 + 顶层未折射前景 UI 覆盖层」
/// - `SURFACE_ROLE_INNER_CONTENT`（经 `set_inner_surface` 绑定）：「玻璃夹层内嵌图标层（不进入 13-Tap 模糊金字塔，在着色器中按深度系数 k 独立清晰折射并位于菲涅尔高光之下）」
/// - `SURFACE_ROLE_UNDERLAY`（默认未绑定）：「底层可折射内容层（Underlay）」，先合入 Backdrop 再经 13-Tap Mip 金字塔被液态玻璃物理折射
#[derive(Default)]
struct CommittedInnerState {
    seq: u64,
    width: u32,
    height: u32,
    bgra: Option<Arc<Vec<u8>>>,
    dmabuf: Option<Arc<DmaBufBufferData>>,
    dmabuf_release: Option<Arc<DeferredWlBufferRelease>>,
    damage: Vec<PhysicalRect>,
}

impl CommittedInnerState {
    fn clear(&mut self, pool: &mut PixelBufferPool) {
        self.seq = 0;
        self.width = 0;
        self.height = 0;
        if let Some(old) = self.bgra.take() {
            pool.recycle_arc(old);
        }
        self.dmabuf = None;
        self.dmabuf_release = None;
        self.damage.clear();
    }
}

pub struct SurfaceUserData {
    pub glass: Arc<GlassSurfaceState>,
    pub role: AtomicU8,
    pending: Mutex<PendingSurfaceState>,
    /// 仅用于 `SURFACE_ROLE_GLASS_OVERLAY` 宿主表面：记录其经 `set_inner_surface` 绑定的专属夹层 `wl_surface`
    bound_inner: Mutex<Option<wl_surface::WlSurface>>,
    /// 仅用于 `SURFACE_ROLE_INNER_CONTENT` 夹层表面：以无环 `ObjectId` 记录归属宿主 `wl_surface`
    inner_owner_host_id: Mutex<Option<ObjectId>>,
    /// 仅用于 `SURFACE_ROLE_INNER_CONTENT` 夹层表面：隔离存放该表面自身提交的像素 / DMA-BUF 状态
    committed_inner: Mutex<CommittedInnerState>,
}

/// 三态缓冲挂载意图：严格区分“本帧未调用 attach”、“显式 attach(None) 卸载表面”与“attach(Some(buf))”
#[derive(Default)]
enum PendingBuffer {
    #[default]
    Unchanged,
    Detach,
    Attach(wl_buffer::WlBuffer),
}

struct PendingSurfaceState {
    buffer: PendingBuffer,
    buffer_scale: i32,
    committed_buffer_scale: i32,
    callbacks: Vec<wl_callback::WlCallback>,
    surface_damage: Vec<PhysicalRect>,
    surface_damage_full: bool,
    buffer_damage: Vec<PhysicalRect>,
    buffer_damage_full: bool,
}

impl Default for PendingSurfaceState {
    fn default() -> Self {
        Self {
            buffer: PendingBuffer::Unchanged,
            buffer_scale: 1,
            committed_buffer_scale: 1,
            callbacks: Vec::new(),
            surface_damage: Vec::new(),
            surface_damage_full: false,
            buffer_damage: Vec::new(),
            buffer_damage_full: false,
        }
    }
}

pub struct GlassSurfaceUserData {
    pub glass: Arc<GlassSurfaceState>,
    pub host_surface: wl_surface::WlSurface,
    pub role_valid: bool,
}

/// 已原子提交的一帧 Wayland Surface 数据（支持 `zwp_linux_dmabuf_v1` 零拷贝句柄与 `Arc<Vec<u8>>` 池化 `wl_shm` 零深拷贝传递）
#[derive(Clone)]
pub struct CommittedFrame {
    pub commit_seq: u64,
    /// 前景 `wl_buffer` 独立递增版本号（仅当客户端 attach 新前景缓冲时递增；纯玻璃面板动画帧保持不变，避免 DMA-BUF 缓存失效！）
    pub overlay_buffer_seq: u64,
    pub width: u32,
    pub height: u32,
    /// 客户端通过 `wl_surface.set_buffer_scale` 声明的整数 HiDPI 缓冲缩放系数（默认 1）
    pub buffer_scale: u32,
    /// 前景覆盖层 BGRA8 Premultiplied Alpha 像素（`wl_shm` 路径，零拷贝共享引用）
    pub bgra_pixels: Arc<Vec<u8>>,
    /// 可选前景零拷贝 DMA-BUF 缓冲区（真机 GPU 通过 `zwp_linux_dmabuf_v1` 提交时非空）
    pub overlay_dmabuf: Option<Arc<DmaBufBufferData>>,
    /// 前景零拷贝 DMA-BUF 延迟 `wl_buffer.release()` 令牌（绑定到 Vulkan `in_flight` Fence 后再释放）
    pub overlay_dmabuf_release: Option<Arc<DeferredWlBufferRelease>>,
    /// 客户端通过 `wl_surface.damage_buffer` 提交的前景脏矩形列表
    pub overlay_damage: Vec<PhysicalRect>,
    /// 可选底层可折射层序列号（0 = 无底层表面）
    pub underlay_seq: u64,
    /// 可选底层可折射层真实像素尺寸（用于自由缩放与 HiDPI 跨尺寸容错合成）
    pub underlay_width: u32,
    pub underlay_height: u32,
    /// 可选底层可折射层 BGRA8 Premultiplied Alpha 像素（位于液态玻璃下方，零拷贝共享引用）
    pub underlay_bgra: Option<Arc<Vec<u8>>>,
    /// 可选底层零拷贝 DMA-BUF 缓冲区
    pub underlay_dmabuf: Option<Arc<DmaBufBufferData>>,
    /// 底层零拷贝 DMA-BUF 延迟 `wl_buffer.release()` 令牌
    pub underlay_dmabuf_release: Option<Arc<DeferredWlBufferRelease>>,
    /// 客户端通过 `wl_surface.damage_buffer` 提交的底层脏矩形列表
    pub underlay_damage: Vec<PhysicalRect>,
    /// 可选玻璃夹层内嵌图标层序列号（0 = 无夹层表面；`z_glass_shell_v1` v4）
    pub inner_seq: u64,
    /// 可选玻璃夹层真实像素尺寸
    pub inner_width: u32,
    pub inner_height: u32,
    /// 可选玻璃夹层 BGRA8 Premultiplied Alpha 清晰透明像素（不进模糊金字塔）
    pub inner_bgra: Option<Arc<Vec<u8>>>,
    /// 可选玻璃夹层零拷贝 DMA-BUF 缓冲区
    pub inner_dmabuf: Option<Arc<DmaBufBufferData>>,
    /// 玻璃夹层零拷贝 DMA-BUF 延迟 `wl_buffer.release()` 令牌
    pub inner_dmabuf_release: Option<Arc<DeferredWlBufferRelease>>,
    /// 客户端通过 `wl_surface.damage_buffer` 提交的玻璃夹层脏矩形列表
    pub inner_damage: Vec<PhysicalRect>,
    pub glass_instances: Vec<GlassInstance>,
    pub sweep: SweepWaveParams,
    pub damage_rects: Vec<PhysicalRect>,
}

impl CommittedFrame {
    /// 返回表面在 Wayland 逻辑坐标系下的尺寸（物理缓冲像素尺寸 ÷ `buffer_scale`），
    /// 供 Pass 3 液态玻璃坐标系、Pass 5 色波坐标系及 `wl_pointer` 鼠标命中映射共享。
    #[inline]
    pub fn logical_size(&self) -> (u32, u32) {
        let s = self.buffer_scale.max(1);
        ((self.width / s).max(1), (self.height / s).max(1))
    }
}

pub struct CompositorState {
    pub output_width: u32,
    pub output_height: u32,
    pub output_scale: f32,
    pub output_refresh_mhz: i32,
    pub outputs: Vec<wl_output::WlOutput>,
    pub start_time: Instant,
    pub commit_seq: u64,
    pub overlay_buffer_seq: u64,
    pub underlay_seq: u64,
    pub underlay_width: u32,
    pub underlay_height: u32,
    pub underlay_bgra: Option<Arc<Vec<u8>>>,
    pub underlay_dmabuf: Option<Arc<DmaBufBufferData>>,
    pub underlay_dmabuf_release: Option<Arc<DeferredWlBufferRelease>>,
    pub underlay_damage: Vec<PhysicalRect>,
    pub inner_seq: u64,
    pub inner_width: u32,
    pub inner_height: u32,
    pub inner_bgra: Option<Arc<Vec<u8>>>,
    pub inner_dmabuf: Option<Arc<DmaBufBufferData>>,
    pub inner_dmabuf_release: Option<Arc<DeferredWlBufferRelease>>,
    pub inner_damage: Vec<PhysicalRect>,
    pub latest_frame: Option<CommittedFrame>,
    pub active_surface: Option<wl_surface::WlSurface>,
    pub active_inner_surface: Option<wl_surface::WlSurface>,
    pub active_underlay_surface: Option<wl_surface::WlSurface>,
    pub underlay_owner_client: Option<ClientId>,
    pub pointers: Vec<(wl_pointer::WlPointer, bool)>,
    pub keyboards: Vec<(wl_keyboard::WlKeyboard, bool)>,
    pub pointer_pos: [f32; 2],
    pub pointer_active: bool,
    pending_frame_callbacks: Vec<wl_callback::WlCallback>,
    inner_seq_counter: u64,
    pixel_pool: PixelBufferPool,
    shm_quota: Arc<ShmQuota>,
    dmabuf_quota: Arc<DmaBufQuota>,
    serial_counter: u32,
}

impl CompositorState {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            output_width: width,
            output_height: height,
            output_scale: 1.0,
            output_refresh_mhz: 60_000,
            outputs: Vec::new(),
            start_time: Instant::now(),
            commit_seq: 0,
            overlay_buffer_seq: 0,
            underlay_seq: 0,
            underlay_width: 0,
            underlay_height: 0,
            underlay_bgra: None,
            underlay_dmabuf: None,
            underlay_dmabuf_release: None,
            underlay_damage: Vec::new(),
            inner_seq: 0,
            inner_width: 0,
            inner_height: 0,
            inner_bgra: None,
            inner_dmabuf: None,
            inner_dmabuf_release: None,
            inner_damage: Vec::new(),
            latest_frame: None,
            active_surface: None,
            active_inner_surface: None,
            active_underlay_surface: None,
            underlay_owner_client: None,
            pointers: Vec::new(),
            keyboards: Vec::new(),
            pointer_pos: [width as f32 * 0.5, height as f32 * 0.3],
            pointer_active: false,
            pending_frame_callbacks: Vec::new(),
            inner_seq_counter: 0,
            pixel_pool: PixelBufferPool::new(6),
            shm_quota: Arc::new(ShmQuota::default()),
            dmabuf_quota: Arc::new(DmaBufQuota::default()),
            serial_counter: 1,
        }
    }

    fn next_inner_seq(&mut self) -> u64 {
        self.inner_seq_counter += 1;
        self.inner_seq_counter
    }

    /// 清空已绑定的背景层（Underlay）状态，并同步镜像至最新帧
    fn clear_underlay_surface_state(&mut self) {
        self.underlay_seq += 1;
        self.underlay_width = 0;
        self.underlay_height = 0;
        if let Some(old) = self.underlay_bgra.take() {
            self.pixel_pool.recycle_arc(old);
        }
        self.underlay_dmabuf = None;
        self.underlay_dmabuf_release = None;
        self.underlay_damage.clear();
        if let Some(existing) = self.latest_frame.as_mut() {
            existing.underlay_seq = self.underlay_seq;
            existing.underlay_width = 0;
            existing.underlay_height = 0;
            if let Some(old) = existing.underlay_bgra.take() {
                self.pixel_pool.recycle_arc(old);
            }
            existing.underlay_dmabuf = None;
            existing.underlay_dmabuf_release = None;
            existing.underlay_damage.clear();
        }
    }

    /// 清空已绑定的玻璃夹层表面状态，并同步镜像至最新帧（用于 `set_inner_surface(None)`、切换新表面或销毁活动夹层）
    fn clear_inner_surface_state(&mut self) {
        self.inner_seq = self.next_inner_seq();
        self.inner_width = 0;
        self.inner_height = 0;
        if let Some(old) = self.inner_bgra.take() {
            self.pixel_pool.recycle_arc(old);
        }
        self.inner_dmabuf = None;
        self.inner_dmabuf_release = None;
        self.inner_damage.clear();
        if let Some(existing) = self.latest_frame.as_mut() {
            existing.inner_seq = self.inner_seq;
            existing.inner_width = 0;
            existing.inner_height = 0;
            if let Some(old) = existing.inner_bgra.take() {
                self.pixel_pool.recycle_arc(old);
            }
            existing.inner_dmabuf = None;
            existing.inner_dmabuf_release = None;
            existing.inner_damage.clear();
        }
    }

    /// 将指定夹层 `wl_surface` 私有提交状态镜像到当前活动合成器状态（及可选 `latest_frame`）
    fn mirror_inner_surface_to_state(
        &mut self,
        inner_surf: &wl_surface::WlSurface,
        mirror_latest_frame: bool,
    ) {
        let snap = inner_surf.data::<SurfaceUserData>().map(|ud| {
            let guard = lock_or_recover(&ud.committed_inner);
            (
                guard.seq,
                guard.width,
                guard.height,
                guard.bgra.clone(),
                guard.dmabuf.clone(),
                guard.dmabuf_release.clone(),
                guard.damage.clone(),
            )
        });
        if let Some((seq, width, height, bgra, dmabuf, dmabuf_release, damage)) = snap {
            if seq > 0 && (bgra.is_some() || dmabuf.is_some()) {
                self.inner_seq = seq;
                self.inner_width = width;
                self.inner_height = height;
                if let Some(old) = self.inner_bgra.take() {
                    self.pixel_pool.recycle_arc(old);
                }
                self.inner_bgra = bgra.clone();
                self.inner_dmabuf = dmabuf.clone();
                self.inner_dmabuf_release = dmabuf_release.clone();
                self.inner_damage = damage.clone();
                if mirror_latest_frame {
                    if let Some(existing) = self.latest_frame.as_mut() {
                        existing.inner_seq = seq;
                        existing.inner_width = width;
                        existing.inner_height = height;
                        if let Some(old) = existing.inner_bgra.take() {
                            self.pixel_pool.recycle_arc(old);
                        }
                        existing.inner_bgra = bgra;
                        existing.inner_dmabuf = dmabuf;
                        existing.inner_dmabuf_release = dmabuf_release;
                        existing.inner_damage = damage;
                    }
                }
                return;
            }
        }
        self.clear_inner_surface_state();
    }

    /// 将活动夹层状态与当前活动宿主玻璃表面 (`active_surface`) 绑定的夹层对齐，杜绝跨客户端串扰
    fn sync_active_inner_from_host(
        &mut self,
        host_surface: &wl_surface::WlSurface,
        mirror_latest_frame: bool,
    ) {
        let bound = host_surface
            .data::<SurfaceUserData>()
            .and_then(|ud| lock_or_recover(&ud.bound_inner).clone());
        if let Some(inner_surf) = bound.filter(|s| s.is_alive()) {
            self.active_inner_surface = Some(inner_surf.clone());
            self.mirror_inner_surface_to_state(&inner_surf, mirror_latest_frame);
        } else if self.active_inner_surface.is_some()
            || self.inner_bgra.is_some()
            || self.inner_dmabuf.is_some()
        {
            self.active_inner_surface = None;
            self.clear_inner_surface_state();
        }
    }

    /// `wl_surface` 显式 `destroy` 或客户端断连 `destroyed` 时的幂等清理：
    /// 释放私有夹层 SHM/像素缓冲、解除父子绑定，并清理失效的 `active_inner_surface` / `active_underlay_surface` / `active_surface` 残留。
    fn cleanup_destroyed_surface(&mut self, surface: &wl_surface::WlSurface, data: &SurfaceUserData) {
        let surf_id = surface.id();
        if let Some(child) = lock_or_recover(&data.bound_inner).take() {
            if let Some(child_ud) = child.data::<SurfaceUserData>() {
                let mut owner = lock_or_recover(&child_ud.inner_owner_host_id);
                if owner.as_ref() == Some(&surf_id) {
                    *owner = None;
                }
            }
        }
        *lock_or_recover(&data.inner_owner_host_id) = None;
        lock_or_recover(&data.committed_inner).clear(&mut self.pixel_pool);

        if self
            .active_inner_surface
            .as_ref()
            .is_some_and(|s| s.id() == surf_id)
        {
            self.active_inner_surface = None;
            self.clear_inner_surface_state();
        }
        if self
            .active_underlay_surface
            .as_ref()
            .is_some_and(|s| s.id() == surf_id)
        {
            self.active_underlay_surface = None;
            if self.active_surface.is_none() {
                self.underlay_owner_client = None;
            }
            self.clear_underlay_surface_state();
        }
        if self
            .active_surface
            .as_ref()
            .is_some_and(|s| s.id() == surf_id)
        {
            self.active_surface = None;
            for (_, entered) in &mut self.pointers {
                *entered = false;
            }
            for (_, entered) in &mut self.keyboards {
                *entered = false;
            }
            if self.active_inner_surface.is_some()
                || self.inner_bgra.is_some()
                || self.inner_dmabuf.is_some()
            {
                self.active_inner_surface = None;
                self.clear_inner_surface_state();
            }
            self.underlay_owner_client = None;
            if self.active_underlay_surface.is_some()
                || self.underlay_bgra.is_some()
                || self.underlay_dmabuf.is_some()
            {
                self.active_underlay_surface = None;
                self.clear_underlay_surface_state();
            }
        }
    }

    /// 校验背景层（`SURFACE_ROLE_UNDERLAY`）提交归属：
    /// 仅允许当前活动玻璃窗口所属客户端（或无活动主表面时的首个归属客户端）更新或卸载全局 Underlay，
    /// 防止多客户端场景下后台/低信任客户端覆盖或清空前景窗口底图。
    fn authorize_underlay_surface(
        &mut self,
        client: &Client,
        surface: &wl_surface::WlSurface,
    ) -> bool {
        let caller_id = client.id();
        if let Some(active) = self.active_surface.as_ref() {
            if active.is_alive() {
                if active.client().as_ref().map(|c| c.id()) == Some(caller_id.clone()) {
                    self.underlay_owner_client = Some(caller_id);
                    self.active_underlay_surface = Some(surface.clone());
                    return true;
                }
                return false;
            }
            self.active_surface = None;
        }
        if self
            .active_underlay_surface
            .as_ref()
            .is_some_and(|s| !s.is_alive())
        {
            self.active_underlay_surface = None;
            self.underlay_owner_client = None;
        }
        match self.underlay_owner_client.as_ref() {
            None => {
                self.underlay_owner_client = Some(caller_id);
                self.active_underlay_surface = Some(surface.clone());
                true
            }
            Some(owner) if *owner == caller_id => {
                self.active_underlay_surface = Some(surface.clone());
                true
            }
            Some(_) => false,
        }
    }

    /// 计算当前输出对应的逻辑布局尺寸（供客户端流式重排与鼠标逻辑坐标映射共用）
    pub fn output_logical_size(&self) -> (u32, u32) {
        let s = self.output_scale.round().clamp(1.0, 4.0) as u32;
        ((self.output_width / s).max(1), (self.output_height / s).max(1))
    }

    /// 当宿主机窗口自由缩放、切换全屏或 DPI 缩放系数变化时，向所有在线 Wayland 客户端广播最新
    /// `wl_output.mode`（物理像素）+ `wl_output.scale` + `wl_output.done`。
    pub fn update_output_mode(
        &mut self,
        phys_width: u32,
        phys_height: u32,
        scale_factor: f64,
        refresh_mhz: i32,
    ) -> bool {
        let new_w = phys_width.max(1);
        let new_h = phys_height.max(1);
        let new_scale_int = if scale_factor.is_finite() && scale_factor > 0.25 {
            scale_factor.round().clamp(1.0, 4.0) as i32
        } else {
            1
        };
        let new_refresh = if refresh_mhz > 0 { refresh_mhz } else { 60_000 };
        self.outputs.retain(|o| o.is_alive());

        let unchanged = self.output_width == new_w
            && self.output_height == new_h
            && (self.output_scale.round() as i32) == new_scale_int
            && self.output_refresh_mhz == new_refresh;
        if unchanged {
            return false;
        }

        self.output_width = new_w;
        self.output_height = new_h;
        self.output_scale = new_scale_int as f32;
        self.output_refresh_mhz = new_refresh;

        for out in &self.outputs {
            out.mode(
                wl_output::Mode::Current | wl_output::Mode::Preferred,
                new_w as i32,
                new_h as i32,
                new_refresh,
            );
            if out.version() >= 2 {
                out.scale(new_scale_int);
                out.done();
            }
        }
        true
    }

    fn next_serial(&mut self) -> u32 {
        let s = self.serial_counter;
        self.serial_counter = self.serial_counter.wrapping_add(1);
        s
    }

    fn timestamp_ms(&self) -> u32 {
        self.start_time.elapsed().as_millis() as u32
    }

    /// 通知 Wayland 客户端本帧已呈现，触发下一帧调度
    pub fn notify_frame_presented(&mut self) {
        let ts = self.timestamp_ms();
        for cb in self.pending_frame_callbacks.drain(..) {
            if cb.is_alive() {
                cb.done(ts);
            }
        }
    }

    /// 由合成器焦点策略显式激活目标玻璃表面：
    /// 切换前向旧焦点发送 `wl_pointer.leave` / `wl_keyboard.leave`，同步切换 Underlay 归属权与夹层绑定。
    pub fn activate_surface(&mut self, surface: &wl_surface::WlSurface) {
        if !surface.is_alive() {
            return;
        }
        let changed = self.active_surface.as_ref() != Some(surface);
        if !changed {
            return;
        }
        self.pointers.retain(|(p, _)| p.is_alive());
        self.keyboards.retain(|(k, _)| k.is_alive());
        let serial = self.next_serial();
        if let Some(prev) = self.active_surface.take() {
            let prev_alive = prev.is_alive();
            let prev_client = prev.client();
            for (ptr, entered) in &mut self.pointers {
                if *entered && prev_alive && ptr.client() == prev_client {
                    ptr.leave(serial, &prev);
                    if ptr.version() >= 5 {
                        ptr.frame();
                    }
                }
                *entered = false;
            }
            for (kb, entered) in &mut self.keyboards {
                if *entered && prev_alive && kb.client() == prev_client {
                    kb.leave(serial, &prev);
                }
                *entered = false;
            }
        } else {
            for (_, entered) in &mut self.pointers {
                *entered = false;
            }
            for (_, entered) in &mut self.keyboards {
                *entered = false;
            }
        }
        self.active_surface = Some(surface.clone());
        let new_owner = surface.client().map(|c| c.id());
        if self.underlay_owner_client.is_some() && self.underlay_owner_client != new_owner {
            self.active_underlay_surface = None;
            self.clear_underlay_surface_state();
        }
        self.underlay_owner_client = new_owner;
        self.sync_active_inner_from_host(surface, false);
    }

    /// 仅当尚无存活的焦点玻璃表面时，将首个提交的表面自动设为初始焦点；
    /// 已存在存活焦点时，非焦点玻璃表面的 `commit` 不得抢占输入焦点或覆盖前景帧。
    fn ensure_initial_active_surface(&mut self, surface: &wl_surface::WlSurface) -> bool {
        if let Some(existing) = self.active_surface.as_ref() {
            if existing.is_alive() {
                return existing == surface;
            }
            self.active_surface = None;
        }
        self.activate_surface(surface);
        self.active_surface.as_ref() == Some(surface)
    }

    pub fn send_pointer_motion(&mut self, x: f64, y: f64) {
        self.pointer_pos = [x as f32, y as f32];
        self.pointer_active = true;
        let Some(surface) = self.active_surface.clone() else {
            return;
        };
        if !surface.is_alive() {
            self.active_surface = None;
            return;
        }
        self.pointers.retain(|(p, _)| p.is_alive());
        let ts = self.timestamp_ms();
        let serial = self.next_serial();
        let target_client = surface.client();
        for (ptr, entered) in &mut self.pointers {
            if ptr.client() != target_client {
                continue;
            }
            if !*entered {
                ptr.enter(serial, &surface, x, y);
                *entered = true;
            }
            ptr.motion(ts, x, y);
            if ptr.version() >= 5 {
                ptr.frame();
            }
        }
    }

    pub fn send_pointer_button(&mut self, linux_button: u32, pressed: bool) {
        let Some(surface) = self.active_surface.clone() else {
            return;
        };
        if !surface.is_alive() {
            self.active_surface = None;
            return;
        }
        self.pointers.retain(|(p, _)| p.is_alive());
        let ts = self.timestamp_ms();
        let serial = self.next_serial();
        let state = if pressed {
            wl_pointer::ButtonState::Pressed
        } else {
            wl_pointer::ButtonState::Released
        };
        let target_client = surface.client();
        for (ptr, _) in &self.pointers {
            if ptr.client() != target_client {
                continue;
            }
            ptr.button(serial, ts, linux_button, state);
            if ptr.version() >= 5 {
                ptr.frame();
            }
        }
    }

    pub fn send_pointer_axis(&mut self, vertical_delta: f64) {
        if vertical_delta.abs() < 1e-4 {
            return;
        }
        let Some(surface) = self.active_surface.clone() else {
            return;
        };
        if !surface.is_alive() {
            self.active_surface = None;
            return;
        }
        self.pointers.retain(|(p, _)| p.is_alive());
        let ts = self.timestamp_ms();
        let target_client = surface.client();
        for (ptr, _) in &self.pointers {
            if ptr.client() != target_client {
                continue;
            }
            ptr.axis(ts, wl_pointer::Axis::VerticalScroll, vertical_delta);
            if ptr.version() >= 5 {
                ptr.frame();
            }
        }
    }

    pub fn send_key(&mut self, evdev_key: u32, pressed: bool) {
        let Some(surface) = self.active_surface.clone() else {
            return;
        };
        if !surface.is_alive() {
            self.active_surface = None;
            return;
        }
        self.keyboards.retain(|(k, _)| k.is_alive());
        let ts = self.timestamp_ms();
        let serial = self.next_serial();
        let state = if pressed {
            wl_keyboard::KeyState::Pressed
        } else {
            wl_keyboard::KeyState::Released
        };
        let target_client = surface.client();
        for (kb, entered) in &mut self.keyboards {
            if kb.client() != target_client {
                continue;
            }
            if !*entered {
                kb.enter(serial, &surface, Vec::new());
                *entered = true;
            }
            kb.key(serial, ts, evdev_key, state);
        }
    }
}

// ---------- wl_compositor & wl_surface & wl_region ----------

impl GlobalDispatch<wl_compositor::WlCompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_compositor::WlCompositor>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_compositor::WlCompositor,
        request: wl_compositor::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                data_init.init(
                    id,
                    SurfaceUserData {
                        glass: Arc::new(GlassSurfaceState::default()),
                        role: AtomicU8::new(SURFACE_ROLE_UNDERLAY),
                        pending: Mutex::new(PendingSurfaceState::default()),
                        bound_inner: Mutex::new(None),
                        inner_owner_host_id: Mutex::new(None),
                        committed_inner: Mutex::new(CommittedInnerState::default()),
                    },
                );
            }
            wl_compositor::Request::CreateRegion { id } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_region::WlRegion, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_region::WlRegion,
        _request: wl_region::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_callback::WlCallback,
        _request: wl_callback::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

fn validate_dmabuf_params(
    data: &DmaBufParamsState,
    width: i32,
    height: i32,
    format: u32,
    flags: u32,
) -> Result<DmaBufBufferData, (zwp_linux_buffer_params_v1::Error, &'static str)> {
    if data.used.swap(true, Ordering::AcqRel) {
        return Err((
            zwp_linux_buffer_params_v1::Error::AlreadyUsed,
            "zwp_linux_buffer_params_v1 was already used",
        ));
    }
    let fail = |err: zwp_linux_buffer_params_v1::Error, msg: &'static str| {
        data.discard_unconsumed_planes();
        Err((err, msg))
    };
    if flags != 0 {
        return fail(
            zwp_linux_buffer_params_v1::Error::InvalidFormat,
            "unsupported DMA-BUF flags (Y_INVERT/INTERLACED/BOTTOM_FIRST not supported)",
        );
    }
    if width <= 0
        || height <= 0
        || (width as usize) > MAX_BUFFER_DIM
        || (height as usize) > MAX_BUFFER_DIM
    {
        return fail(
            zwp_linux_buffer_params_v1::Error::InvalidDimensions,
            "invalid DMA-BUF dimensions",
        );
    }
    if drm_fourcc_to_vk_format(format).is_none() {
        return fail(
            zwp_linux_buffer_params_v1::Error::InvalidFormat,
            "unsupported DMA-BUF DRM FourCC format",
        );
    }
    let mut planes = std::mem::take(&mut *lock_or_recover(&data.planes));
    if planes.is_empty() {
        return fail(
            zwp_linux_buffer_params_v1::Error::Incomplete,
            "no DMA-BUF planes added",
        );
    }
    planes.sort_by_key(|p| p.plane_idx);
    let primary_modifier = planes[0].modifier;
    for (expected_idx, plane) in planes.iter().enumerate() {
        if plane.plane_idx as usize != expected_idx {
            drop(planes);
            return fail(
                zwp_linux_buffer_params_v1::Error::Incomplete,
                "DMA-BUF plane indices must be contiguous starting from 0",
            );
        }
        if plane.modifier != primary_modifier {
            drop(planes);
            return fail(
                zwp_linux_buffer_params_v1::Error::InvalidFormat,
                "DMA-BUF planes must share an identical DRM format modifier",
            );
        }
    }
    let Some(min_stride) = (width as u32).checked_mul(4) else {
        drop(planes);
        return fail(
            zwp_linux_buffer_params_v1::Error::InvalidDimensions,
            "DMA-BUF row stride overflow",
        );
    };
    if planes[0].stride < min_stride {
        drop(planes);
        return fail(
            zwp_linux_buffer_params_v1::Error::OutOfBounds,
            "DMA-BUF plane 0 stride smaller than width * 4",
        );
    }
    // 校验 plane 0 末行字节偏移不会发生 64 位整数溢出且不超过单池合理上限
    let span_ok = (height as u64)
        .checked_sub(1)
        .and_then(|rows| rows.checked_mul(planes[0].stride as u64))
        .and_then(|v| (planes[0].offset as u64).checked_add(v))
        .and_then(|v| v.checked_add(min_stride as u64))
        .is_some_and(|end| end <= (MAX_SHM_POOL_SIZE as u64) * 2);
    if !span_ok {
        drop(planes);
        return fail(
            zwp_linux_buffer_params_v1::Error::OutOfBounds,
            "DMA-BUF plane 0 offset + stride * height overflows bounds",
        );
    }
    Ok(DmaBufBufferData {
        width: width as u32,
        height: height as u32,
        format,
        flags,
        planes,
    })
}

impl Dispatch<wl_surface::WlSurface, SurfaceUserData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_surface::WlSurface,
        request: wl_surface::Request,
        data: &SurfaceUserData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_surface::Request::Attach { buffer, .. } => {
                let mut pending = lock_or_recover(&data.pending);
                pending.buffer = match buffer {
                    Some(b) => PendingBuffer::Attach(b),
                    None => PendingBuffer::Detach,
                };
            }
            wl_surface::Request::Frame { callback } => {
                let cb = data_init.init(callback, ());
                let mut pending = lock_or_recover(&data.pending);
                if pending.callbacks.len() >= MAX_PENDING_CALLBACKS {
                    if let Some(old) = pending.callbacks.first() {
                        if old.is_alive() {
                            old.done(state.timestamp_ms());
                        }
                    }
                    pending.callbacks.remove(0);
                }
                pending.callbacks.push(cb);
            }
            wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            } => {
                if width > 0 && height > 0 {
                    let mut pending = lock_or_recover(&data.pending);
                    if !pending.surface_damage_full {
                        if pending.surface_damage.len() >= MAX_PENDING_DAMAGE_RECTS {
                            // 仅置位整帧脏区标志，不在逻辑坐标队列中插入物理宽高，彻底避免 Commit 阶段重复乘以 committed_scale
                            pending.surface_damage.clear();
                            pending.surface_damage_full = true;
                        } else {
                            pending.surface_damage.push(PhysicalRect {
                                x,
                                y,
                                width,
                                height,
                            });
                        }
                    }
                }
            }
            wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if width > 0 && height > 0 {
                    let mut pending = lock_or_recover(&data.pending);
                    if !pending.buffer_damage_full {
                        if pending.buffer_damage.len() >= MAX_PENDING_DAMAGE_RECTS {
                            pending.buffer_damage.clear();
                            pending.buffer_damage_full = true;
                        } else {
                            pending.buffer_damage.push(PhysicalRect {
                                x,
                                y,
                                width,
                                height,
                            });
                        }
                    }
                }
            }
            wl_surface::Request::SetBufferScale { scale } => {
                if scale <= 0 {
                    resource.post_error(
                        wl_surface::Error::InvalidScale,
                        "wl_surface.set_buffer_scale must be positive",
                    );
                } else {
                    let mut pending = lock_or_recover(&data.pending);
                    pending.buffer_scale = scale.min(8);
                }
            }
            wl_surface::Request::Commit => {
                let mut pending = lock_or_recover(&data.pending);
                let next_buf = std::mem::take(&mut pending.buffer);
                pending.committed_buffer_scale = pending.buffer_scale.max(1);
                let committed_scale = pending.committed_buffer_scale;
                let full_damage = pending.surface_damage_full || pending.buffer_damage_full;
                pending.surface_damage_full = false;
                pending.buffer_damage_full = false;
                let mut buf_damage = std::mem::take(&mut pending.buffer_damage);
                let surf_damage = std::mem::take(&mut pending.surface_damage);
                if full_damage {
                    buf_damage.clear();
                    buf_damage.push(PhysicalRect {
                        x: 0,
                        y: 0,
                        width: state.output_width as i32,
                        height: state.output_height as i32,
                    });
                } else {
                    for r in surf_damage {
                        if buf_damage.len() >= MAX_PENDING_DAMAGE_RECTS {
                            buf_damage.clear();
                            buf_damage.push(PhysicalRect {
                                x: 0,
                                y: 0,
                                width: state.output_width as i32,
                                height: state.output_height as i32,
                            });
                            break;
                        }
                        buf_damage.push(PhysicalRect {
                            x: r.x.saturating_mul(committed_scale),
                            y: r.y.saturating_mul(committed_scale),
                            width: r.width.saturating_mul(committed_scale),
                            height: r.height.saturating_mul(committed_scale),
                        });
                    }
                }
                let ts = state.timestamp_ms();
                state.pending_frame_callbacks.retain(|c| c.is_alive());
                let this_client_id = client.id();
                for cb in pending.callbacks.drain(..) {
                    // 1. 单客户端隔离上限：优先驱逐该客户端自身最旧的帧回调，不波及其他客户端
                    let mut client_cb_count = 0usize;
                    let mut first_client_idx = None;
                    for (idx, existing) in state.pending_frame_callbacks.iter().enumerate() {
                        if existing.client().as_ref().map(|c| c.id()) == Some(this_client_id.clone())
                        {
                            client_cb_count += 1;
                            if first_client_idx.is_none() {
                                first_client_idx = Some(idx);
                            }
                        }
                    }
                    if client_cb_count >= MAX_CLIENT_FRAME_CALLBACKS {
                        if let Some(evict_idx) = first_client_idx {
                            let old = state.pending_frame_callbacks.remove(evict_idx);
                            if old.is_alive() {
                                old.done(ts);
                            }
                        }
                    }
                    // 2. 全局队列满时公平驱逐持有最多挂起回调的客户端中最旧的一枚
                    if state.pending_frame_callbacks.len() >= MAX_GLOBAL_FRAME_CALLBACKS {
                        let mut counts: Vec<(Option<ClientId>, usize, usize)> = Vec::new();
                        for (idx, existing) in state.pending_frame_callbacks.iter().enumerate() {
                            let cid = existing.client().map(|c| c.id());
                            if let Some(entry) = counts.iter_mut().find(|e| e.0 == cid) {
                                entry.1 += 1;
                            } else {
                                counts.push((cid, 1, idx));
                            }
                        }
                        let evict_idx = counts
                            .into_iter()
                            .max_by_key(|&(_, count, _)| count)
                            .map(|(_, _, first_idx)| first_idx)
                            .unwrap_or(0);
                        let old = state.pending_frame_callbacks.remove(evict_idx);
                        if old.is_alive() {
                            old.done(ts);
                        }
                    }
                    state.pending_frame_callbacks.push(cb);
                }
                drop(pending);

                let role = data.role.load(Ordering::Acquire);
                if role == SURFACE_ROLE_INNER_CONTENT {
                    // 通过 z_glass_surface_v1.set_inner_surface 绑定的「玻璃夹层清晰内嵌图标层（uInnerContent）」
                    let has_owner = lock_or_recover(&data.inner_owner_host_id).is_some();
                    let is_active = state
                        .active_inner_surface
                        .as_ref()
                        .is_some_and(|s| s == resource);
                    match next_buf {
                        PendingBuffer::Attach(buf) => match buf.data::<WaylandBufferData>() {
                            Some(WaylandBufferData::Shm(buf_data)) => {
                                if has_owner {
                                    let hint = (buf_data.width as usize)
                                        .saturating_mul(buf_data.height as usize)
                                        .saturating_mul(4);
                                    let scratch = state.pixel_pool.take(hint);
                                    let mut updated = false;
                                    match buf_data.pool.copy_pixels_into(
                                        buf_data.offset,
                                        buf_data.stride,
                                        buf_data.width as usize,
                                        buf_data.height as usize,
                                        scratch,
                                    ) {
                                        Ok(mut pixels) => {
                                            if buf_data.format == wl_shm::Format::Xrgb8888 {
                                                for px in pixels.as_chunks_mut::<4>().0 {
                                                    px[3] = 255;
                                                }
                                            }
                                            let shared = Arc::new(pixels);
                                            let seq = state.next_inner_seq();
                                            let mut committed =
                                                lock_or_recover(&data.committed_inner);
                                            committed.seq = seq;
                                            committed.width = buf_data.width;
                                            committed.height = buf_data.height;
                                            committed.dmabuf = None;
                                            committed.dmabuf_release = None;
                                            if let Some(old) = committed.bgra.replace(shared) {
                                                state.pixel_pool.recycle_arc(old);
                                            }
                                            committed.damage = buf_damage;
                                            updated = true;
                                            // SHM 像素已完整拷贝至 CPU Vec<u8>，立即归还 wl_buffer 给客户端复用
                                            if buf.is_alive() {
                                                buf.release();
                                            }
                                        }
                                        Err(ShmCopyError::TruncatedSigbus) => {
                                            // 拷贝失败时保留上一有效帧，不破坏已提交状态
                                            buf_data.pool.post_shm_error(
                                                wl_shm::Error::InvalidFd,
                                                "wl_shm backing file truncated during read (SIGBUS guarded)",
                                            );
                                        }
                                        Err(ShmCopyError::InvalidBounds) => {
                                            buf_data.pool.post_shm_error(
                                                wl_shm::Error::InvalidStride,
                                                "wl_shm buffer bounds or stride invalid",
                                            );
                                        }
                                        Err(ShmCopyError::OutOfMemory) => {
                                            eprintln!(
                                                "[WaylandCompositor] warning: host OOM copying inner wl_shm ({}x{}); preserving previous frame",
                                                buf_data.width, buf_data.height
                                            );
                                            if buf.is_alive() {
                                                buf.release();
                                            }
                                        }
                                    }
                                    if updated && is_active {
                                        state.mirror_inner_surface_to_state(resource, true);
                                    }
                                } else if buf.is_alive() {
                                    buf.release();
                                }
                            }
                            Some(WaylandBufferData::DmaBuf { data: dmabuf, .. }) => {
                                if has_owner {
                                    let dmabuf = Arc::clone(dmabuf);
                                    let rel = Arc::new(DeferredWlBufferRelease::new(buf));
                                    let seq = state.next_inner_seq();
                                    {
                                        let mut committed = lock_or_recover(&data.committed_inner);
                                        committed.seq = seq;
                                        committed.width = dmabuf.width;
                                        committed.height = dmabuf.height;
                                        // 切换至 DMA-BUF 时同步回收旧 SHM 像素，避免回退路径渲染陈旧像素
                                        if let Some(old) = committed.bgra.take() {
                                            state.pixel_pool.recycle_arc(old);
                                        }
                                        committed.dmabuf = Some(dmabuf);
                                        committed.dmabuf_release = Some(rel);
                                        committed.damage = buf_damage;
                                    }
                                    if is_active {
                                        state.mirror_inner_surface_to_state(resource, true);
                                    }
                                } else if buf.is_alive() {
                                    buf.release();
                                }
                            }
                            Some(WaylandBufferData::Invalid) | None => {}
                        },
                        PendingBuffer::Detach => {
                            lock_or_recover(&data.committed_inner).clear(&mut state.pixel_pool);
                            if is_active {
                                state.clear_inner_surface_state();
                            }
                        }
                        PendingBuffer::Unchanged => {}
                    }
                    return;
                }

                if role == SURFACE_ROLE_UNDERLAY {
                    // 未绑定 z_glass_surface_v1 的 wl_surface 作为「底层可折射内容层（Underlay）」；
                    // 仅允许当前活动主表面所属客户端（或首个合法归属客户端）更新，杜绝多客户端背景劫持
                    if !state.authorize_underlay_surface(client, resource) {
                        if let PendingBuffer::Attach(buf) = next_buf {
                            if buf.is_alive() {
                                buf.release();
                            }
                        }
                        return;
                    }
                    match next_buf {
                        PendingBuffer::Attach(buf) => match buf.data::<WaylandBufferData>() {
                            Some(WaylandBufferData::Shm(buf_data)) => {
                                let hint = (buf_data.width as usize)
                                    .saturating_mul(buf_data.height as usize)
                                    .saturating_mul(4);
                                let scratch = state.pixel_pool.take(hint);
                                match buf_data.pool.copy_pixels_into(
                                    buf_data.offset,
                                    buf_data.stride,
                                    buf_data.width as usize,
                                    buf_data.height as usize,
                                    scratch,
                                ) {
                                    Ok(mut pixels) => {
                                        if buf_data.format == wl_shm::Format::Xrgb8888 {
                                            for px in pixels.as_chunks_mut::<4>().0 {
                                                px[3] = 255;
                                            }
                                        }
                                        let shared = Arc::new(pixels);
                                        state.underlay_seq += 1;
                                        state.underlay_width = buf_data.width;
                                        state.underlay_height = buf_data.height;
                                        state.underlay_dmabuf = None;
                                        state.underlay_dmabuf_release = None;
                                        if let Some(old) =
                                            state.underlay_bgra.replace(Arc::clone(&shared))
                                        {
                                            state.pixel_pool.recycle_arc(old);
                                        }
                                        state.underlay_damage = buf_damage.clone();
                                        if let Some(existing) = state.latest_frame.as_mut() {
                                            existing.underlay_seq = state.underlay_seq;
                                            existing.underlay_width = state.underlay_width;
                                            existing.underlay_height = state.underlay_height;
                                            existing.underlay_dmabuf = None;
                                            existing.underlay_dmabuf_release = None;
                                            if let Some(old) = existing.underlay_bgra.replace(shared)
                                            {
                                                state.pixel_pool.recycle_arc(old);
                                            }
                                            existing.underlay_damage = buf_damage;
                                        }
                                        // SHM 像素已完整拷贝至 CPU 侧，立即释放该 wl_buffer 供客户端复用
                                        if buf.is_alive() {
                                            buf.release();
                                        }
                                    }
                                    Err(ShmCopyError::TruncatedSigbus) => {
                                        buf_data.pool.post_shm_error(
                                            wl_shm::Error::InvalidFd,
                                            "wl_shm backing file truncated during read (SIGBUS guarded)",
                                        );
                                    }
                                    Err(ShmCopyError::InvalidBounds) => {
                                        buf_data.pool.post_shm_error(
                                            wl_shm::Error::InvalidStride,
                                            "wl_shm buffer bounds or stride invalid",
                                        );
                                    }
                                    Err(ShmCopyError::OutOfMemory) => {
                                        eprintln!(
                                            "[WaylandCompositor] warning: host OOM copying underlay wl_shm ({}x{}); preserving previous frame",
                                            buf_data.width, buf_data.height
                                        );
                                        if buf.is_alive() {
                                            buf.release();
                                        }
                                    }
                                }
                            }
                            Some(WaylandBufferData::DmaBuf { data: dmabuf, .. }) => {
                                // 零拷贝 DMA-BUF 不在 commit 时立即 release，交由 RAII 令牌在 GPU Fence 完成后释放；
                                // 同时回收旧 SHM 像素，避免回退路径渲染陈旧像素
                                let dmabuf = Arc::clone(dmabuf);
                                let rel = Arc::new(DeferredWlBufferRelease::new(buf));
                                state.underlay_seq += 1;
                                state.underlay_width = dmabuf.width;
                                state.underlay_height = dmabuf.height;
                                if let Some(old) = state.underlay_bgra.take() {
                                    state.pixel_pool.recycle_arc(old);
                                }
                                state.underlay_dmabuf = Some(Arc::clone(&dmabuf));
                                state.underlay_dmabuf_release = Some(Arc::clone(&rel));
                                state.underlay_damage = buf_damage.clone();
                                if let Some(existing) = state.latest_frame.as_mut() {
                                    existing.underlay_seq = state.underlay_seq;
                                    existing.underlay_width = state.underlay_width;
                                    existing.underlay_height = state.underlay_height;
                                    if let Some(old) = existing.underlay_bgra.take() {
                                        state.pixel_pool.recycle_arc(old);
                                    }
                                    existing.underlay_dmabuf = Some(dmabuf);
                                    existing.underlay_dmabuf_release = Some(rel);
                                    existing.underlay_damage = buf_damage;
                                }
                            }
                            Some(WaylandBufferData::Invalid) | None => {}
                        },
                        PendingBuffer::Detach => {
                            // 显式 wl_surface.attach(None, 0, 0)：卸载/清空 Underlay 表面
                            state.clear_underlay_surface_state();
                        }
                        PendingBuffer::Unchanged => {}
                    }
                    return;
                }

                // 零帧差原子提交：将 z_glass_shell_v1 的 pending 面板、全屏色波与 wl_buffer 像素在同一 commit 切换
                // 保持在表面自身逻辑缓冲坐标系（1.0），由 Vulkan 侧以 uScreenSize = frame.(width, height) 精确映射至原生物理视口
                data.glass.commit();

                // 仅当尚无焦点窗口时才自动激活首个提交表面；已有活动焦点时后台玻璃表面不得抢占焦点或覆盖主帧
                if !state.ensure_initial_active_surface(resource) {
                    if let PendingBuffer::Attach(buf) = next_buf {
                        if buf.is_alive() {
                            buf.release();
                        }
                    }
                    return;
                }

                let mut glass_instances = Vec::new();
                let _gen = data.glass.collect_instances(
                    0.0,
                    0.0,
                    1.0,
                    &mut glass_instances,
                );
                let sweep = data.glass.committed_sweep(0.0, 0.0, 1.0);
                let damage_rects = glass_instances
                    .iter()
                    .map(expanded_glass_damage)
                    .collect();

                let committed_buf_scale = committed_scale.max(1) as u32;

                match next_buf {
                    PendingBuffer::Attach(buf) => match buf.data::<WaylandBufferData>() {
                        Some(WaylandBufferData::Shm(buf_data)) => {
                            let hint = (buf_data.width as usize)
                                .saturating_mul(buf_data.height as usize)
                                .saturating_mul(4);
                            let scratch = state.pixel_pool.take(hint);
                            match buf_data.pool.copy_pixels_into(
                                buf_data.offset,
                                buf_data.stride,
                                buf_data.width as usize,
                                buf_data.height as usize,
                                scratch,
                            ) {
                                Ok(mut pixels) => {
                                    if buf_data.format == wl_shm::Format::Xrgb8888 {
                                        for px in pixels.as_chunks_mut::<4>().0 {
                                            px[3] = 255;
                                        }
                                    }
                                    let shared = Arc::new(pixels);
                                    state.commit_seq += 1;
                                    state.overlay_buffer_seq += 1;
                                    if let Some(prev_frame) =
                                        state.latest_frame.replace(CommittedFrame {
                                            commit_seq: state.commit_seq,
                                            overlay_buffer_seq: state.overlay_buffer_seq,
                                            width: buf_data.width,
                                            height: buf_data.height,
                                            buffer_scale: committed_buf_scale,
                                            bgra_pixels: shared,
                                            overlay_dmabuf: None,
                                            overlay_dmabuf_release: None,
                                            overlay_damage: buf_damage,
                                            underlay_seq: state.underlay_seq,
                                            underlay_width: state.underlay_width,
                                            underlay_height: state.underlay_height,
                                            underlay_bgra: state.underlay_bgra.clone(),
                                            underlay_dmabuf: state.underlay_dmabuf.clone(),
                                            underlay_dmabuf_release: state
                                                .underlay_dmabuf_release
                                                .clone(),
                                            underlay_damage: state.underlay_damage.clone(),
                                            inner_seq: state.inner_seq,
                                            inner_width: state.inner_width,
                                            inner_height: state.inner_height,
                                            inner_bgra: state.inner_bgra.clone(),
                                            inner_dmabuf: state.inner_dmabuf.clone(),
                                            inner_dmabuf_release: state
                                                .inner_dmabuf_release
                                                .clone(),
                                            inner_damage: state.inner_damage.clone(),
                                            glass_instances,
                                            sweep,
                                            damage_rects,
                                        })
                                    {
                                        state.pixel_pool.recycle_arc(prev_frame.bgra_pixels);
                                        if let Some(u) = prev_frame.underlay_bgra {
                                            state.pixel_pool.recycle_arc(u);
                                        }
                                        if let Some(i) = prev_frame.inner_bgra {
                                            state.pixel_pool.recycle_arc(i);
                                        }
                                    }
                                    // SHM 像素已完整拷贝至 CPU Vec<u8>，立即归还 wl_buffer 给客户端复用
                                    if buf.is_alive() {
                                        buf.release();
                                    }
                                }
                                Err(ShmCopyError::TruncatedSigbus) => {
                                    buf_data.pool.post_shm_error(
                                        wl_shm::Error::InvalidFd,
                                        "wl_shm backing file truncated during read (SIGBUS guarded)",
                                    );
                                }
                                Err(ShmCopyError::InvalidBounds) => {
                                    buf_data.pool.post_shm_error(
                                        wl_shm::Error::InvalidStride,
                                        "wl_shm buffer bounds or stride invalid",
                                    );
                                }
                                Err(ShmCopyError::OutOfMemory) => {
                                    eprintln!(
                                        "[WaylandCompositor] warning: host OOM copying overlay wl_shm ({}x{}); preserving previous frame",
                                        buf_data.width, buf_data.height
                                    );
                                    if buf.is_alive() {
                                        buf.release();
                                    }
                                }
                            }
                        }
                        Some(WaylandBufferData::DmaBuf { data: dmabuf, .. }) => {
                            let dmabuf = Arc::clone(dmabuf);
                            let rel = Arc::new(DeferredWlBufferRelease::new(buf));
                            state.commit_seq += 1;
                            state.overlay_buffer_seq += 1;
                            if let Some(prev_frame) = state.latest_frame.replace(CommittedFrame {
                                commit_seq: state.commit_seq,
                                overlay_buffer_seq: state.overlay_buffer_seq,
                                width: dmabuf.width,
                                height: dmabuf.height,
                                buffer_scale: committed_buf_scale,
                                bgra_pixels: Arc::new(Vec::new()),
                                overlay_dmabuf: Some(dmabuf),
                                overlay_dmabuf_release: Some(rel),
                                overlay_damage: buf_damage,
                                underlay_seq: state.underlay_seq,
                                underlay_width: state.underlay_width,
                                underlay_height: state.underlay_height,
                                underlay_bgra: state.underlay_bgra.clone(),
                                underlay_dmabuf: state.underlay_dmabuf.clone(),
                                underlay_dmabuf_release: state.underlay_dmabuf_release.clone(),
                                underlay_damage: state.underlay_damage.clone(),
                                inner_seq: state.inner_seq,
                                inner_width: state.inner_width,
                                inner_height: state.inner_height,
                                inner_bgra: state.inner_bgra.clone(),
                                inner_dmabuf: state.inner_dmabuf.clone(),
                                inner_dmabuf_release: state.inner_dmabuf_release.clone(),
                                inner_damage: state.inner_damage.clone(),
                                glass_instances,
                                sweep,
                                damage_rects,
                            }) {
                                state.pixel_pool.recycle_arc(prev_frame.bgra_pixels);
                                if let Some(u) = prev_frame.underlay_bgra {
                                    state.pixel_pool.recycle_arc(u);
                                }
                                if let Some(i) = prev_frame.inner_bgra {
                                    state.pixel_pool.recycle_arc(i);
                                }
                            }
                        }
                        Some(WaylandBufferData::Invalid) | None => {}
                    },
                    PendingBuffer::Detach => {
                        // 显式 wl_surface.attach(None, 0, 0)：卸载/隐藏前景与玻璃表面
                        state.commit_seq += 1;
                        state.overlay_buffer_seq += 1;
                        if let Some(prev_frame) = state.latest_frame.take() {
                            state.pixel_pool.recycle_arc(prev_frame.bgra_pixels);
                            if let Some(u) = prev_frame.underlay_bgra {
                                state.pixel_pool.recycle_arc(u);
                            }
                            if let Some(i) = prev_frame.inner_bgra {
                                state.pixel_pool.recycle_arc(i);
                            }
                        }
                    }
                    PendingBuffer::Unchanged => {
                        if let Some(existing) = state.latest_frame.as_mut() {
                            // 纯玻璃动画提交（未 attach 新 wl_buffer）：仅递增 commit_seq，保持 overlay_buffer_seq 不变，
                            // 避免前景 DMA-BUF / SHM 纹理缓存失效与重复导入！
                            state.commit_seq += 1;
                            existing.commit_seq = state.commit_seq;
                            existing.buffer_scale = committed_buf_scale;
                            existing.overlay_damage = buf_damage;
                            existing.underlay_seq = state.underlay_seq;
                            existing.underlay_width = state.underlay_width;
                            existing.underlay_height = state.underlay_height;
                            existing.underlay_bgra = state.underlay_bgra.clone();
                            existing.underlay_dmabuf = state.underlay_dmabuf.clone();
                            existing.underlay_dmabuf_release = state.underlay_dmabuf_release.clone();
                            existing.underlay_damage = state.underlay_damage.clone();
                            existing.inner_seq = state.inner_seq;
                            existing.inner_width = state.inner_width;
                            existing.inner_height = state.inner_height;
                            existing.inner_bgra = state.inner_bgra.clone();
                            existing.inner_dmabuf = state.inner_dmabuf.clone();
                            existing.inner_dmabuf_release = state.inner_dmabuf_release.clone();
                            existing.inner_damage = state.inner_damage.clone();
                            existing.glass_instances = glass_instances;
                            existing.sweep = sweep;
                            existing.damage_rects = damage_rects;
                        }
                    }
                }
            }
            wl_surface::Request::Destroy => {
                state.cleanup_destroyed_surface(resource, data);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &wl_surface::WlSurface,
        data: &SurfaceUserData,
    ) {
        state.cleanup_destroyed_surface(resource, data);
    }
}

// ---------- wl_shm & wl_shm_pool & wl_buffer ----------

impl GlobalDispatch<wl_shm::WlShm, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_shm::WlShm>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let shm = data_init.init(resource, ());
        shm.format(wl_shm::Format::Argb8888);
        shm.format(wl_shm::Format::Xrgb8888);
    }
}

impl Dispatch<wl_shm::WlShm, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_shm::WlShm,
        request: wl_shm::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = request {
            if size <= 0 || (size as usize) > MAX_SHM_POOL_SIZE {
                data_init.init(id, Arc::new(ShmPoolData::invalid(Some(resource.clone()))));
                resource.post_error(
                    wl_shm::Error::InvalidStride,
                    format!("invalid wl_shm_pool size: {size}"),
                );
                return;
            }
            let client_quota = client
                .get_data::<HarnessClientData>()
                .map(|d| Arc::clone(&d.shm_quota));
            match ShmPoolData::new_with_shm(
                fd,
                size as usize,
                Some(resource.clone()),
                Some(Arc::clone(&state.shm_quota)),
                client_quota,
            ) {
                Ok(pool) => {
                    data_init.init(id, Arc::new(pool));
                }
                Err(err) => {
                    data_init.init(id, Arc::new(ShmPoolData::invalid(Some(resource.clone()))));
                    let code = if err.kind() == std::io::ErrorKind::OutOfMemory {
                        wl_shm::Error::InvalidStride
                    } else {
                        wl_shm::Error::InvalidFd
                    };
                    resource.post_error(code, format!("failed to mmap client wl_shm_pool: {err}"));
                }
            }
        }
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, Arc<ShmPoolData>> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &wl_shm_pool::WlShmPool,
        request: wl_shm_pool::Request,
        data: &Arc<ShmPoolData>,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let fmt = match format {
                    WEnum::Value(f @ (wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888)) => f,
                    _ => {
                        data_init.init(id, WaylandBufferData::Invalid);
                        data.post_shm_error_or_pool(
                            resource,
                            wl_shm::Error::InvalidFormat,
                            "unsupported wl_shm format (expected ARGB8888 or XRGB8888)",
                        );
                        return;
                    }
                };
                if offset < 0
                    || width <= 0
                    || height <= 0
                    || stride <= 0
                    || (width as usize) > MAX_BUFFER_DIM
                    || (height as usize) > MAX_BUFFER_DIM
                {
                    data_init.init(id, WaylandBufferData::Invalid);
                    data.post_shm_error_or_pool(
                        resource,
                        wl_shm::Error::InvalidStride,
                        "invalid wl_shm buffer dimensions, offset, or stride",
                    );
                    return;
                }
                let u_off = offset as usize;
                let u_w = width as usize;
                let u_h = height as usize;
                let u_stride = stride as usize;
                let row_bytes = match u_w.checked_mul(4) {
                    Some(rb) if u_stride >= rb => rb,
                    _ => {
                        data_init.init(id, WaylandBufferData::Invalid);
                        data.post_shm_error_or_pool(
                            resource,
                            wl_shm::Error::InvalidStride,
                            "wl_shm stride smaller than width * 4",
                        );
                        return;
                    }
                };
                let bounds_ok = u_h
                    .checked_sub(1)
                    .and_then(|rows| rows.checked_mul(u_stride))
                    .and_then(|v| u_off.checked_add(v))
                    .and_then(|v| v.checked_add(row_bytes))
                    .is_some_and(|end| end <= data.logical_size());
                if !bounds_ok {
                    data_init.init(id, WaylandBufferData::Invalid);
                    data.post_shm_error_or_pool(
                        resource,
                        wl_shm::Error::InvalidStride,
                        "wl_shm buffer exceeds pool bounds",
                    );
                    return;
                }
                data_init.init(
                    id,
                    WaylandBufferData::Shm(ShmBufferData {
                        pool: Arc::clone(data),
                        offset: u_off,
                        width: width as u32,
                        height: height as u32,
                        stride: u_stride,
                        format: fmt,
                    }),
                );
            }
            wl_shm_pool::Request::Resize { size } => {
                if size <= 0 {
                    data.post_shm_error_or_pool(
                        resource,
                        wl_shm::Error::InvalidStride,
                        "wl_shm_pool.resize size <= 0",
                    );
                    return;
                }
                if let Err((err_code, msg)) = data.resize(size as usize) {
                    data.post_shm_error_or_pool(resource, err_code, msg);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, WaylandBufferData> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_buffer::WlBuffer,
        _request: wl_buffer::Request,
        _data: &WaylandBufferData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---------- zwp_linux_dmabuf_v1 (v3) 零拷贝 GPU 缓冲协议 ----------

impl GlobalDispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let dmabuf = data_init.init(resource, ());
        for &(fourcc, modifier) in ADVERTISED_DMABUF_FORMATS {
            dmabuf.format(fourcc);
            if dmabuf.version() >= 3 {
                dmabuf.modifier(fourcc, (modifier >> 32) as u32, modifier as u32);
            }
        }
    }
}

impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        request: zwp_linux_dmabuf_v1::Request,
        _data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_linux_dmabuf_v1::Request::CreateParams { params_id } = request {
            let client_quota = client
                .get_data::<HarnessClientData>()
                .map(|d| Arc::clone(&d.dmabuf_quota));
            if let Some(ref cq) = client_quota {
                if !cq.try_acquire_param() {
                    data_init.init(params_id, DmaBufParamsState::invalid());
                    client.kill(
                        dhandle,
                        wayland_server::backend::protocol::ProtocolError {
                            code: 2u32, // WL_DISPLAY_ERROR_NO_MEMORY
                            object_id: 1,
                            object_interface: "wl_display".to_string(),
                            message: "exceeded per-client active zwp_linux_buffer_params_v1 limit"
                                .to_string(),
                        },
                    );
                    return;
                }
            }
            if !state.dmabuf_quota.try_acquire_param() {
                if let Some(ref cq) = client_quota {
                    cq.release_param();
                }
                data_init.init(params_id, DmaBufParamsState::invalid());
                client.kill(
                    dhandle,
                    wayland_server::backend::protocol::ProtocolError {
                        code: 2u32, // WL_DISPLAY_ERROR_NO_MEMORY
                        object_id: 1,
                        object_interface: "wl_display".to_string(),
                        message: "exceeded global active zwp_linux_buffer_params_v1 limit"
                            .to_string(),
                    },
                );
                return;
            }
            data_init.init(
                params_id,
                DmaBufParamsState::new_with_quota(Arc::clone(&state.dmabuf_quota), client_quota),
            );
        }
    }
}

impl Dispatch<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, DmaBufParamsState>
    for CompositorState
{
    fn request(
        _state: &mut Self,
        client: &Client,
        resource: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        request: zwp_linux_buffer_params_v1::Request,
        data: &DmaBufParamsState,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_linux_buffer_params_v1::Request::Add {
                fd,
                plane_idx,
                offset,
                stride,
                modifier_hi,
                modifier_lo,
            } => {
                if data.used.load(Ordering::Acquire) {
                    resource.post_error(
                        zwp_linux_buffer_params_v1::Error::AlreadyUsed,
                        "cannot add plane after create/create_immed",
                    );
                    return;
                }
                if (plane_idx as usize) >= MAX_DMABUF_PLANES {
                    resource.post_error(
                        zwp_linux_buffer_params_v1::Error::PlaneIdx,
                        format!("plane_idx {plane_idx} out of range (max 0..3)"),
                    );
                    return;
                }
                if stride == 0 {
                    resource.post_error(
                        zwp_linux_buffer_params_v1::Error::OutOfBounds,
                        "DMA-BUF plane stride cannot be 0",
                    );
                    return;
                }
                let modifier = ((modifier_hi as u64) << 32) | (modifier_lo as u64);
                let mut planes = lock_or_recover(&data.planes);
                if planes.iter().any(|p| p.plane_idx == plane_idx) {
                    resource.post_error(
                        zwp_linux_buffer_params_v1::Error::PlaneSet,
                        format!("duplicate DMA-BUF plane_idx {plane_idx}"),
                    );
                    return;
                }
                if !data.try_reserve_fd() {
                    drop(fd);
                    client.kill(
                        dhandle,
                        wayland_server::backend::protocol::ProtocolError {
                            code: 2u32, // WL_DISPLAY_ERROR_NO_MEMORY
                            object_id: 1,
                            object_interface: "wl_display".to_string(),
                            message: "exceeded DMA-BUF active file descriptor quota".to_string(),
                        },
                    );
                    return;
                }
                planes.push(DmaBufPlane {
                    fd,
                    plane_idx,
                    offset,
                    stride,
                    modifier,
                });
            }
            zwp_linux_buffer_params_v1::Request::Create {
                width,
                height,
                format,
                flags,
            } => match validate_dmabuf_params(data, width, height, format, flags.into()) {
                Ok(buf_data) => {
                    let Some(lease) = data.try_transfer_to_buffer_lease(buf_data.planes.len())
                    else {
                        drop(buf_data);
                        data.discard_unconsumed_planes();
                        resource.failed();
                        return;
                    };
                    match client.create_resource::<wl_buffer::WlBuffer, _, CompositorState>(
                        dhandle,
                        1,
                        WaylandBufferData::DmaBuf {
                            data: Arc::new(buf_data),
                            _lease: lease,
                        },
                    ) {
                        Ok(buf) => resource.created(&buf),
                        Err(_) => resource.failed(),
                    }
                }
                Err((zwp_linux_buffer_params_v1::Error::AlreadyUsed, msg)) => {
                    resource.post_error(zwp_linux_buffer_params_v1::Error::AlreadyUsed, msg);
                }
                Err(_) => resource.failed(),
            },
            zwp_linux_buffer_params_v1::Request::CreateImmed {
                buffer_id,
                width,
                height,
                format,
                flags,
            } => match validate_dmabuf_params(data, width, height, format, flags.into()) {
                Ok(buf_data) => {
                    let Some(lease) = data.try_transfer_to_buffer_lease(buf_data.planes.len())
                    else {
                        drop(buf_data);
                        data.discard_unconsumed_planes();
                        data_init.init(buffer_id, WaylandBufferData::Invalid);
                        client.kill(
                            dhandle,
                            wayland_server::backend::protocol::ProtocolError {
                                code: 2u32, // WL_DISPLAY_ERROR_NO_MEMORY
                                object_id: 1,
                                object_interface: "wl_display".to_string(),
                                message: "exceeded active DMA-BUF wl_buffer quota".to_string(),
                            },
                        );
                        return;
                    };
                    data_init.init(
                        buffer_id,
                        WaylandBufferData::DmaBuf {
                            data: Arc::new(buf_data),
                            _lease: lease,
                        },
                    );
                }
                Err((err_code, msg)) => {
                    data_init.init(buffer_id, WaylandBufferData::Invalid);
                    resource.post_error(err_code, msg);
                }
            },
            zwp_linux_buffer_params_v1::Request::Destroy => {
                data.release_all();
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        _resource: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        data: &DmaBufParamsState,
    ) {
        data.release_all();
    }
}

// ---------- wl_output ----------

impl GlobalDispatch<wl_output::WlOutput, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        handle: &DisplayHandle,
        client: &Client,
        resource: New<wl_output::WlOutput>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let out = data_init.init(resource, ());
        state.outputs.retain(|o| o.is_alive());
        let client_id = client.id();
        let client_bound = state
            .outputs
            .iter()
            .filter(|o| o.client().as_ref().map(|c| c.id()) == Some(client_id.clone()))
            .count();
        if client_bound >= MAX_CLIENT_BOUND_OUTPUTS {
            client.kill(
                handle,
                wayland_server::backend::protocol::ProtocolError {
                    code: 2u32, // WL_DISPLAY_ERROR_NO_MEMORY
                    object_id: 1,
                    object_interface: "wl_display".to_string(),
                    message: "exceeded per-client bound wl_output limit".to_string(),
                },
            );
            return;
        }
        if state.outputs.len() < MAX_BOUND_OUTPUTS {
            state.outputs.push(out.clone());
        } else {
            eprintln!(
                "[WaylandCompositor] global wl_output tracking table full ({MAX_BOUND_OUTPUTS}); delivering initial mode without killing client"
            );
        }
        out.geometry(
            0,
            0,
            340,
            212,
            wl_output::Subpixel::HorizontalRgb,
            "Liquid Glass Kit".into(),
            "Vulkan 1.3 Direct Display".into(),
            wl_output::Transform::Normal,
        );
        out.mode(
            wl_output::Mode::Current | wl_output::Mode::Preferred,
            state.output_width as i32,
            state.output_height as i32,
            state.output_refresh_mhz,
        );
        if out.version() >= 2 {
            out.scale(state.output_scale.round().max(1.0) as i32);
            out.done();
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_output::WlOutput,
        _request: wl_output::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---------- wl_seat / wl_pointer / wl_keyboard ----------

impl GlobalDispatch<wl_seat::WlSeat, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_seat::WlSeat>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let seat = data_init.init(resource, ());
        seat.capabilities(wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard);
        if seat.version() >= 2 {
            seat.name("seat0".into());
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &wl_seat::WlSeat,
        request: wl_seat::Request,
        _data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_seat::Request::GetPointer { id } => {
                let ptr = data_init.init(id, ());
                state.pointers.retain(|(p, _)| p.is_alive());
                let client_id = client.id();
                let client_bound = state
                    .pointers
                    .iter()
                    .filter(|(p, _)| p.client().as_ref().map(|c| c.id()) == Some(client_id.clone()))
                    .count();
                if client_bound >= MAX_CLIENT_BOUND_INPUT_DEVICES {
                    client.kill(
                        dhandle,
                        wayland_server::backend::protocol::ProtocolError {
                            code: 2u32, // WL_DISPLAY_ERROR_NO_MEMORY
                            object_id: 1,
                            object_interface: "wl_display".to_string(),
                            message: "exceeded per-client bound wl_pointer limit".to_string(),
                        },
                    );
                    return;
                }
                if state.pointers.len() < MAX_BOUND_INPUT_DEVICES {
                    state.pointers.push((ptr, false));
                } else {
                    eprintln!(
                        "[WaylandCompositor] global wl_pointer limit reached ({MAX_BOUND_INPUT_DEVICES}); skipping registration without killing client"
                    );
                }
            }
            wl_seat::Request::GetKeyboard { id } => {
                let kb = data_init.init(id, ());
                state.keyboards.retain(|(k, _)| k.is_alive());
                let client_id = client.id();
                let client_bound = state
                    .keyboards
                    .iter()
                    .filter(|(k, _)| k.client().as_ref().map(|c| c.id()) == Some(client_id.clone()))
                    .count();
                if client_bound >= MAX_CLIENT_BOUND_INPUT_DEVICES {
                    client.kill(
                        dhandle,
                        wayland_server::backend::protocol::ProtocolError {
                            code: 2u32, // WL_DISPLAY_ERROR_NO_MEMORY
                            object_id: 1,
                            object_interface: "wl_display".to_string(),
                            message: "exceeded per-client bound wl_keyboard limit".to_string(),
                        },
                    );
                    return;
                }
                if state.keyboards.len() < MAX_BOUND_INPUT_DEVICES {
                    state.keyboards.push((kb, false));
                } else {
                    eprintln!(
                        "[WaylandCompositor] global wl_keyboard limit reached ({MAX_BOUND_INPUT_DEVICES}); skipping registration without killing client"
                    );
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_pointer::WlPointer,
        _request: wl_pointer::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_keyboard::WlKeyboard,
        _request: wl_keyboard::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

// ---------- z_glass_shell_v1 & z_glass_surface_v1 ----------

impl GlobalDispatch<z_glass_shell_v1::ZGlassShellV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<z_glass_shell_v1::ZGlassShellV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<z_glass_shell_v1::ZGlassShellV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &z_glass_shell_v1::ZGlassShellV1,
        request: z_glass_shell_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let z_glass_shell_v1::Request::GetGlassSurface { id, surface } = request {
            let (glass, conflict) = match surface.data::<SurfaceUserData>() {
                Some(ud) => {
                    let conflict = ud
                        .role
                        .compare_exchange(
                            SURFACE_ROLE_UNDERLAY,
                            SURFACE_ROLE_GLASS_OVERLAY,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_err();
                    (Arc::clone(&ud.glass), conflict)
                }
                None => (Arc::new(GlassSurfaceState::default()), false),
            };
            data_init.init(
                id,
                GlassSurfaceUserData {
                    glass,
                    host_surface: surface,
                    role_valid: !conflict,
                },
            );
            if conflict {
                resource.post_error(
                    z_glass_shell_v1::Error::Role,
                    "wl_surface already has a z_glass_surface_v1 or inner-content role bound",
                );
            }
        }
    }
}

impl Dispatch<z_glass_surface_v1::ZGlassSurfaceV1, GlassSurfaceUserData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &z_glass_surface_v1::ZGlassSurfaceV1,
        request: z_glass_surface_v1::Request,
        data: &GlassSurfaceUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.role_valid {
            return;
        }
        match request {
            z_glass_surface_v1::Request::ClearPanels => {
                data.glass.clear_pending();
            }
            z_glass_surface_v1::Request::AddPanel {
                x,
                y,
                width,
                height,
                corner_radius,
                blur_lod,
                refraction_px,
                rim_width_px,
                tint_rgba8,
                saturation,
                luminance_roll_off,
                shadow_bleed_px,
                shadow_alpha,
            } => {
                let r = corner_radius as f32;
                data.glass.push_pending(PendingGlassPanel {
                    x: x as f32,
                    y: y as f32,
                    width: width as f32,
                    height: height as f32,
                    style: GlassStyle {
                        corner_radii: [r; 4],
                        corner_radius: r,
                        blur_lod: blur_lod as f32,
                        refraction_px: refraction_px as f32,
                        rim_width_px: rim_width_px as f32,
                        tint: unpack_rgba8(tint_rgba8),
                        saturation: saturation as f32,
                        luminance_roll_off: luminance_roll_off as f32,
                        shadow_bleed_px: shadow_bleed_px as f32,
                        shadow_alpha: shadow_alpha as f32,
                        ..Default::default()
                    },
                });
            }
            z_glass_surface_v1::Request::SetLastOptics {
                material_mode,
                dispersion,
                bevel_ratio,
                press_amount,
                light_x,
                light_y,
                light_radius,
                light_strength,
            } => {
                let material = match material_mode {
                    1 => GlassMaterial::Tinted,
                    2 => GlassMaterial::Bezel,
                    _ => GlassMaterial::Clear,
                };
                data.glass.set_last_pending_optics(
                    material,
                    dispersion as f32,
                    bevel_ratio as f32,
                    press_amount as f32,
                    [
                        light_x as f32,
                        light_y as f32,
                        light_radius as f32,
                        light_strength as f32,
                    ],
                );
            }
            z_glass_surface_v1::Request::SetLastCorners {
                r_tl,
                r_tr,
                r_br,
                r_bl,
            } => {
                data.glass
                    .set_last_pending_corners([r_tl as f32, r_tr as f32, r_br as f32, r_bl as f32]);
            }
            z_glass_surface_v1::Request::SetLastLens {
                blur_edge,
                magnification,
                frost_amount,
                inner_shading,
                rim_intensity,
                caustic_strength,
                outline_rgba8,
                outline_width_px,
            } => {
                data.glass.set_last_pending_lens(
                    blur_edge as f32,
                    magnification as f32,
                    frost_amount as f32,
                    inner_shading as f32,
                    rim_intensity as f32,
                    caustic_strength as f32,
                    unpack_rgba8(outline_rgba8),
                    outline_width_px as f32,
                );
            }
            z_glass_surface_v1::Request::SetLastBlob {
                dx,
                dy,
                width,
                height,
                radius,
                melt_k,
                neck_x,
                neck_width,
            } => {
                data.glass.set_last_pending_blob(GlassMorphBlob {
                    dx: dx as f32,
                    dy: dy as f32,
                    width: width as f32,
                    height: height as f32,
                    radius: radius as f32,
                    melt_k: melt_k as f32,
                    neck_x: neck_x as f32,
                    neck_width: neck_width as f32,
                });
            }
            z_glass_surface_v1::Request::AddLastDroplet {
                dx,
                dy,
                radius,
                melt_k,
            } => {
                data.glass.add_last_pending_droplet(GlassDroplet {
                    dx: dx as f32,
                    dy: dy as f32,
                    radius: radius as f32,
                    melt_k: melt_k as f32,
                });
            }
            z_glass_surface_v1::Request::SetLastMotion {
                stretch_x,
                stretch_y,
                glow_amount,
            } => {
                data.glass.set_last_pending_motion(
                    stretch_x as f32,
                    stretch_y as f32,
                    glow_amount as f32,
                );
            }
            z_glass_surface_v1::Request::SetSweepWave {
                active,
                origin_mode,
                origin_x,
                origin_y,
                progress,
                lean,
                color0_rgba8,
                color1_rgba8,
                color2_rgba8,
                color3_rgba8,
            } => {
                data.glass.set_pending_sweep(SweepWaveParams {
                    active: active != 0,
                    origin_mode,
                    origin_px: [origin_x as f32, origin_y as f32],
                    progress: progress as f32,
                    lean: lean as f32,
                    colors: [
                        unpack_rgba8(color0_rgba8),
                        unpack_rgba8(color1_rgba8),
                        unpack_rgba8(color2_rgba8),
                        unpack_rgba8(color3_rgba8),
                    ],
                });
            }
            z_glass_surface_v1::Request::SetInnerSurface { surface } => {
                let host_id = data.host_surface.id();
                let is_active_host = state
                    .active_surface
                    .as_ref()
                    .is_some_and(|s| s == &data.host_surface);
                match surface {
                    Some(surf) => {
                        if surf.client().is_none_or(|c| c.id() != client.id()) {
                            resource.post_error(
                                z_glass_surface_v1::Error::InvalidSurface,
                                "inner wl_surface does not belong to calling client",
                            );
                            return;
                        }
                        let mut role_error: Option<&'static str> = None;
                        if let Some(ud) = surf.data::<SurfaceUserData>() {
                            match ud.role.compare_exchange(
                                SURFACE_ROLE_UNDERLAY,
                                SURFACE_ROLE_INNER_CONTENT,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            ) {
                                Ok(_) | Err(SURFACE_ROLE_INNER_CONTENT) => {
                                    let mut owner = lock_or_recover(&ud.inner_owner_host_id);
                                    if owner.as_ref().is_some_and(|id| id != &host_id) {
                                        role_error = Some(
                                            "wl_surface is already bound as inner_surface of another z_glass_surface_v1",
                                        );
                                    } else {
                                        *owner = Some(host_id.clone());
                                    }
                                }
                                Err(_) => {
                                    role_error = Some(
                                        "wl_surface already has z_glass_surface_v1 overlay role; cannot also be inner content",
                                    );
                                }
                            }
                        }
                        if let Some(msg) = role_error {
                            resource.post_error(z_glass_surface_v1::Error::Role, msg);
                            return;
                        }

                        // 记录在宿主表面私有的 bound_inner 中；若替换了先前绑定的旧夹层则解绑并回收旧缓冲
                        let old_bound = data
                            .host_surface
                            .data::<SurfaceUserData>()
                            .and_then(|hud| lock_or_recover(&hud.bound_inner).replace(surf.clone()));
                        if let Some(prev) = old_bound.filter(|p| p != &surf) {
                            if let Some(pud) = prev.data::<SurfaceUserData>() {
                                let mut owner = lock_or_recover(&pud.inner_owner_host_id);
                                if owner.as_ref() == Some(&host_id) {
                                    *owner = None;
                                }
                                drop(owner);
                                lock_or_recover(&pud.committed_inner).clear(&mut state.pixel_pool);
                            }
                        }
                        // 仅当宿主表面为当前活动表面时才更新全局活动夹层状态，杜绝非活动/跨客户端劫持
                        if is_active_host {
                            state.sync_active_inner_from_host(&data.host_surface, true);
                        }
                    }
                    None => {
                        let old_bound = data
                            .host_surface
                            .data::<SurfaceUserData>()
                            .and_then(|hud| lock_or_recover(&hud.bound_inner).take());
                        if let Some(prev) = old_bound {
                            if let Some(pud) = prev.data::<SurfaceUserData>() {
                                let mut owner = lock_or_recover(&pud.inner_owner_host_id);
                                if owner.as_ref() == Some(&host_id) {
                                    *owner = None;
                                }
                                drop(owner);
                                lock_or_recover(&pud.committed_inner).clear(&mut state.pixel_pool);
                            }
                        }
                        if is_active_host {
                            state.active_inner_surface = None;
                            state.clear_inner_surface_state();
                        }
                    }
                }
            }
            z_glass_surface_v1::Request::SetLastInnerDepth { depth } => {
                data.glass.set_last_pending_inner_depth(depth as f32);
            }
            z_glass_surface_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

/// 校验并创建仅属主可访问（`0o700`、非符号链接、UID 归属匹配）的 Wayland 运行时目录：
/// 通过 `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` 打开目录句柄后，在同一 FD 上执行
/// `fstat` 校验与 `fchmod(fd, 0o700)`，彻底消除 `symlink_metadata` 与 `set_permissions` 之间的路径 TOCTOU 竞争窗口。
#[cfg(unix)]
fn ensure_secure_runtime_dir(runtime_dir: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::io::FromRawFd;

    if runtime_dir == Path::new("/tmp") || runtime_dir == Path::new("/var/tmp") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to bind Wayland socket directly in shared /tmp or /var/tmp; use a UID-private subdirectory",
        ));
    }

    let c_path = CString::new(runtime_dir.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Wayland runtime_dir contains interior NUL byte",
        )
    })?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let raw_fd = unsafe { libc::open(c_path.as_ptr(), flags) };
    let dir_fd = if raw_fd >= 0 {
        unsafe { OwnedFd::from_raw_fd(raw_fd) }
    } else {
        let open_err = std::io::Error::last_os_error();
        if open_err.raw_os_error() == Some(libc::ENOENT) {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            match builder.create(runtime_dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            let retry_fd = unsafe { libc::open(c_path.as_ptr(), flags) };
            if retry_fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            unsafe { OwnedFd::from_raw_fd(retry_fd) }
        } else if open_err.raw_os_error() == Some(libc::ELOOP)
            || open_err.raw_os_error() == Some(libc::ENOTDIR)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "Wayland runtime_dir '{}' must be a real directory (not a symlink)",
                    runtime_dir.display()
                ),
            ));
        } else {
            return Err(open_err);
        }
    };

    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(dir_fd.as_raw_fd(), &mut st) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "Wayland runtime_dir '{}' is not a directory",
                runtime_dir.display()
            ),
        ));
    }
    let my_uid = unsafe { libc::geteuid() };
    if st.st_uid != my_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "Wayland runtime_dir '{}' is owned by uid {}, expected {my_uid}",
                runtime_dir.display(),
                st.st_uid
            ),
        ));
    }
    if unsafe { libc::fchmod(dir_fd.as_raw_fd(), 0o700) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// 严格校验 Wayland 套接字名称（F-04）：
/// 必须是单段纯文件名（拒绝空串、`.`、`..`、`/`、`\`、`\0`、控制字符及 `.lock` 后缀），
/// 且拼接后的绝对路径长度不得超过 Linux `sockaddr_un.sun_path` 的 107 字节上限，
/// 杜绝路径穿越与越界任意文件删除风险。
pub fn validate_socket_name(runtime_dir: &Path, socket_name: &str) -> std::io::Result<()> {
    use std::path::Component;

    if socket_name.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Wayland socket name cannot be empty",
        ));
    }
    if socket_name == "." || socket_name == ".." {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid Wayland socket name '{socket_name}'"),
        ));
    }
    if socket_name.contains('/')
        || socket_name.contains('\\')
        || socket_name.contains('\0')
        || socket_name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "Wayland socket name '{socket_name}' must be a single path segment without separators or control characters"
            ),
        ));
    }
    if socket_name.ends_with(".lock") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("Wayland socket name '{socket_name}' must not end with '.lock'"),
        ));
    }
    let mut comps = Path::new(socket_name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("Wayland socket name '{socket_name}' must be a single normal filename"),
            ));
        }
    }

    let socket_path = runtime_dir.join(socket_name);
    #[cfg(unix)]
    let path_bytes = {
        use std::os::unix::ffi::OsStrExt;
        socket_path.as_os_str().as_bytes().len()
    };
    #[cfg(not(unix))]
    let path_bytes = socket_path.to_string_lossy().len();

    // Linux sockaddr_un.sun_path 为 108 字节（含结尾 NUL），最大有效路径 107 字节
    const MAX_UNIX_SUN_PATH_BYTES: usize = 107;
    if path_bytes > MAX_UNIX_SUN_PATH_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "Wayland socket path '{}' is {} bytes, exceeding sockaddr_un.sun_path limit ({} bytes)",
                socket_path.display(),
                path_bytes,
                MAX_UNIX_SUN_PATH_BYTES
            ),
        ));
    }
    Ok(())
}

/// 仅安全清理残留的 Unix 套接字或 `.lock` 常规文件，拒绝删除符号链接、目录或无关普通文件
fn remove_stale_socket_artifact(path: &Path, expect_socket: bool) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let ft = meta.file_type();
    if ft.is_symlink() || ft.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing to remove symlink or directory at Wayland socket artifact '{}'",
                path.display()
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if expect_socket && !ft.is_socket() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "refusing to remove non-socket file at Wayland socket path '{}'",
                    path.display()
                ),
            ));
        }
        if !expect_socket && !ft.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to remove non-regular file at Wayland lock path '{}'",
                    path.display()
                ),
            ));
        }
    }
    std::fs::remove_file(path)
}

/// 封装真实 Wayland Display 与 Unix Socket 监听循环
pub struct WaylandCompositorServer {
    pub display: Display<CompositorState>,
    pub state: CompositorState,
    socket: ListeningSocket,
    pub runtime_dir: PathBuf,
    pub socket_name: String,
    pub socket_path: PathBuf,
    pub lock_path: PathBuf,
}

impl WaylandCompositorServer {
    pub fn start(
        runtime_dir: &Path,
        socket_name: &str,
        width: u32,
        height: u32,
    ) -> std::io::Result<Self> {
        Self::start_with_dmabuf(runtime_dir, socket_name, width, height, false)
    }

    /// 启动 Wayland 合成器监听服务；当 `advertise_dmabuf == true` 时同时广播 `zwp_linux_dmabuf_v1` v3 零拷贝全局对象
    pub fn start_with_dmabuf(
        runtime_dir: &Path,
        socket_name: &str,
        width: u32,
        height: u32,
        advertise_dmabuf: bool,
    ) -> std::io::Result<Self> {
        validate_socket_name(runtime_dir, socket_name)?;

        #[cfg(unix)]
        ensure_secure_runtime_dir(runtime_dir)?;
        #[cfg(not(unix))]
        std::fs::create_dir_all(runtime_dir)?;

        let socket_path = runtime_dir.join(socket_name);
        let lock_path = runtime_dir.join(format!("{socket_name}.lock"));
        remove_stale_socket_artifact(&socket_path, true)?;
        remove_stale_socket_artifact(&lock_path, false)?;

        let display: Display<CompositorState> =
            Display::new().map_err(|e| std::io::Error::other(e.to_string()))?;
        let dh = display.handle();

        dh.create_global::<CompositorState, wl_compositor::WlCompositor, ()>(4, ());
        dh.create_global::<CompositorState, wl_shm::WlShm, ()>(1, ());
        dh.create_global::<CompositorState, wl_output::WlOutput, ()>(2, ());
        dh.create_global::<CompositorState, wl_seat::WlSeat, ()>(5, ());
        dh.create_global::<CompositorState, z_glass_shell_v1::ZGlassShellV1, ()>(4, ());
        if advertise_dmabuf {
            dh.create_global::<CompositorState, zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()>(3, ());
        }

        let socket = ListeningSocket::bind_absolute(socket_path.clone())
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
            if let Ok(lock_meta) = std::fs::symlink_metadata(&lock_path) {
                if !lock_meta.file_type().is_symlink() {
                    std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600))?;
                }
            }
        }

        Ok(Self {
            display,
            state: CompositorState::new(width, height),
            socket,
            runtime_dir: runtime_dir.to_path_buf(),
            socket_name: socket_name.to_string(),
            socket_path,
            lock_path,
        })
    }

    /// 接受新 Wayland 客户端并派发协议请求（非阻塞）
    pub fn poll_once(&mut self) -> std::io::Result<()> {
        let mut dh = self.display.handle();
        while let Some(stream) = self.socket.accept()? {
            dh.insert_client(stream, Arc::new(HarnessClientData::new()))?;
        }
        self.display.dispatch_clients(&mut self.state)?;
        if let Err(e) = self.display.flush_clients() {
            if e.kind() != std::io::ErrorKind::WouldBlock {
                return Err(e);
            }
        }
        Ok(())
    }
}

impl Drop for WaylandCompositorServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::io::FromRawFd;

    fn make_memfd(bytes: &[u8]) -> OwnedFd {
        let raw = unsafe { libc::memfd_create(c"lg-shm-test".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(raw >= 0, "memfd_create failed");
        let mut file = unsafe { std::fs::File::from_raw_fd(raw) };
        file.write_all(bytes).expect("write memfd");
        OwnedFd::from(file)
    }

    #[test]
    fn shm_rejects_malicious_stride_overflow_and_logical_size_violation() {
        // 物理文件 16KB，但逻辑 pool 大小声明为 4096B
        let fd = make_memfd(&vec![0xAAu8; 16384]);
        let pool = ShmPoolData::new(fd, 4096).expect("valid pool");

        // 1. 恶意 stride < width * 4（曾绕过 offset + stride*height 检查并在 copy_from_slice 越界 Panic）
        let err = pool.copy_pixels_into(0, 4, 1920, 1, Vec::new());
        assert_eq!(err, Err(ShmCopyError::InvalidBounds));

        // 2. 整数溢出 / 超大分辨率
        let err_ovf = pool.copy_pixels_into(0, usize::MAX, 16, 16, Vec::new());
        assert_eq!(err_ovf, Err(ShmCopyError::InvalidBounds));
        let err_huge = pool.copy_pixels_into(0, 100_000, 20_000, 1, Vec::new());
        assert_eq!(err_huge, Err(ShmCopyError::InvalidBounds));

        // 3. 超出逻辑 pool.size（4096B），即使物理文件更大（16KB）也必须拒绝
        let err_oob = pool.copy_pixels_into(0, 64 * 4, 64, 32, Vec::new());
        assert_eq!(err_oob, Err(ShmCopyError::InvalidBounds));

        // 4. 合法拷贝正常通过
        let ok = pool
            .copy_pixels_into(0, 32 * 4, 32, 32, Vec::new())
            .expect("valid 32x32 copy");
        assert_eq!(ok.len(), 4096);
        assert!(ok.iter().all(|&b| b == 0xAA));
    }

    #[test]
    fn shm_truncated_fd_triggers_sigbus_guard_without_crashing() {
        let fd = make_memfd(&vec![0x55u8; 16384]);
        let trunc_fd = fd.try_clone().expect("dup memfd");
        let pool = ShmPoolData::new(fd, 16384).expect("valid pool");

        // 模拟恶意客户端在 wl_shm.create_pool 之后调用 ftruncate(fd, 0)
        let rc = unsafe { libc::ftruncate(trunc_fd.as_raw_fd(), 0) };
        assert_eq!(rc, 0, "ftruncate failed");

        // 在 SIGBUS 守卫下读取：合成器不得崩溃，且必须返回 TruncatedSigbus 并废止该池
        let res = pool.copy_pixels_into(0, 64 * 4, 64, 64, Vec::new());
        assert_eq!(res, Err(ShmCopyError::TruncatedSigbus));
        // 废止后的再次读取直接返回 InvalidBounds
        assert_eq!(
            pool.copy_pixels_into(0, 4, 1, 1, Vec::new()),
            Err(ShmCopyError::InvalidBounds)
        );
    }

    #[test]
    fn dmabuf_params_validation_rejects_empty_bad_format_bad_stride_and_reuse() {
        use crate::dmabuf::{DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};

        // 空 planes 拒绝
        let p_empty = DmaBufParamsState::default();
        assert_eq!(
            validate_dmabuf_params(&p_empty, 64, 64, DRM_FORMAT_ARGB8888, 0).unwrap_err().0,
            zwp_linux_buffer_params_v1::Error::Incomplete
        );
        // 重入使用同一 params 对象拒绝
        assert_eq!(
            validate_dmabuf_params(&p_empty, 64, 64, DRM_FORMAT_ARGB8888, 0).unwrap_err().0,
            zwp_linux_buffer_params_v1::Error::AlreadyUsed
        );

        // 非法尺寸 / 格式拒绝
        let p_dim = DmaBufParamsState::default();
        assert_eq!(
            validate_dmabuf_params(&p_dim, 0, 64, DRM_FORMAT_ARGB8888, 0).unwrap_err().0,
            zwp_linux_buffer_params_v1::Error::InvalidDimensions
        );
        let p_fmt = DmaBufParamsState::default();
        assert_eq!(
            validate_dmabuf_params(&p_fmt, 64, 64, 0xDEAD_BEEF, 0).unwrap_err().0,
            zwp_linux_buffer_params_v1::Error::InvalidFormat
        );

        // stride < width * 4 拒绝
        let p_stride = DmaBufParamsState::default();
        lock_or_recover(&p_stride.planes).push(DmaBufPlane {
            fd: make_memfd(&[0u8; 4096]),
            plane_idx: 0,
            offset: 0,
            stride: 16, // < 64 * 4
            modifier: DRM_FORMAT_MOD_LINEAR,
        });
        assert_eq!(
            validate_dmabuf_params(&p_stride, 64, 64, DRM_FORMAT_ARGB8888, 0)
                .unwrap_err()
                .0,
            zwp_linux_buffer_params_v1::Error::OutOfBounds
        );
    }

    #[test]
    fn glass_surface_state_caps_pending_panels_against_oom_dos() {
        let gs = GlassSurfaceState::default();
        for i in 0..2000 {
            gs.push_pending(PendingGlassPanel {
                x: i as f32,
                y: 0.0,
                width: 40.0,
                height: 40.0,
                style: GlassStyle::default(),
            });
        }
        gs.commit();
        let mut out = Vec::new();
        gs.collect_instances(0.0, 0.0, 1.0, &mut out);
        assert_eq!(out.len(), smithay_liquid_glass::MAX_PENDING_GLASS_PANELS);
    }

    #[test]
    fn sigbus_guard_scales_beyond_32_concurrent_threads() {
        use std::sync::Barrier;

        let n_threads = 48usize;
        let barrier = Arc::new(Barrier::new(n_threads));
        let mut handles = Vec::with_capacity(n_threads);
        for tid in 0..n_threads {
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let data = vec![(tid as u8).wrapping_add(1); 4096];
                let res = with_sigbus_guard(data.as_ptr(), data.len(), || {
                    b.wait();
                    data.iter().map(|&x| x as usize).sum::<usize>()
                });
                assert_eq!(res, Ok(4096 * ((tid as u8).wrapping_add(1) as usize)));
            }));
        }
        for h in handles {
            h.join().expect("thread panicked");
        }
    }

    #[cfg(unix)]
    #[test]
    fn wayland_socket_and_runtime_dir_enforce_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "lg-wl-perm-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let server = WaylandCompositorServer::start(&dir, "wayland-perm-0", 320, 200)
            .expect("start wayland server");
        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let sock_mode = std::fs::metadata(&server.socket_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "runtime_dir must be owner-only 0700");
        assert_eq!(sock_mode, 0o600, "wayland socket must be owner-only 0600");
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn wl_output_broadcasts_live_mode_scale_and_done_to_connected_clients() {
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{wl_output as c_output, wl_registry as c_registry};
        use wayland_client::{Connection, Dispatch as CDispatch, QueueHandle};

        #[derive(Default)]
        struct ProbeClient {
            output: Option<c_output::WlOutput>,
            modes: Vec<(i32, i32, i32)>,
            scales: Vec<i32>,
            done_count: usize,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for ProbeClient {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "wl_output" && state.output.is_none() {
                        state.output = Some(reg.bind(name, version.min(2), qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_output::WlOutput, ()> for ProbeClient {
            fn event(
                state: &mut Self,
                _: &c_output::WlOutput,
                ev: c_output::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    c_output::Event::Mode {
                        width,
                        height,
                        refresh,
                        ..
                    } => state.modes.push((width, height, refresh)),
                    c_output::Event::Scale { factor } => state.scales.push(factor),
                    c_output::Event::Done => state.done_count += 1,
                    _ => {}
                }
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "lg-wl-out-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let mut server = WaylandCompositorServer::start(&dir, "wayland-out-0", 1280, 720)
            .expect("start wayland server");
        let stream = UnixStream::connect(&server.socket_path).expect("connect client");
        let conn = Connection::from_socket(stream).expect("wayland client conn");
        let mut eq = conn.new_event_queue::<ProbeClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = ProbeClient::default();

        // 1. 完成初始绑定并接收初始 wl_output 1280x720@60Hz, scale=1
        conn.flush().unwrap();
        for _ in 0..10 {
            server.poll_once().unwrap();
            let _ = eq.dispatch_pending(&mut client);
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(&mut client);
            conn.flush().unwrap();
            if client.done_count >= 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(client.modes.last().copied(), Some((1280, 720, 60_000)));
        assert_eq!(client.scales.last().copied(), Some(1));
        assert_eq!(client.done_count, 1);

        // 2. 宿主机动态缩放至 2560x1440 @ 120Hz (2x HiDPI) -> 验证实时广播
        assert!(server.state.update_output_mode(2560, 1440, 2.0, 120_000));
        assert_eq!(server.state.output_logical_size(), (1280, 720));
        server.display.flush_clients().unwrap();

        for _ in 0..10 {
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(&mut client);
            if client.done_count >= 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(client.modes.last().copied(), Some((2560, 1440, 120_000)));
        assert_eq!(client.scales.last().copied(), Some(2));
        assert_eq!(client.done_count, 2);

        drop(conn);
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shm_quota_enforces_pool_and_byte_limits_and_releases_on_drop() {
        let quota = Arc::new(ShmQuota::default());
        let fd1 = make_memfd(&vec![0u8; 4096]);
        let p1 = ShmPoolData::new_with_shm(fd1, 4096, None, Some(Arc::clone(&quota)), None)
            .expect("within quota");
        assert_eq!(quota.active_pools.load(Ordering::Acquire), 1);
        assert_eq!(quota.total_bytes.load(Ordering::Acquire), 4096);

        // 模拟接近配额上限后拒绝超额 resize 与超额新建池
        quota
            .total_bytes
            .store(MAX_TOTAL_SHM_BYTES - 1024, Ordering::Release);
        let fd2 = make_memfd(&vec![0u8; 4096]);
        let err = ShmPoolData::new_with_shm(fd2, 4096, None, Some(Arc::clone(&quota)), None);
        assert!(err.is_err(), "pool exceeding MAX_TOTAL_SHM_BYTES must be rejected");
        assert_eq!(
            quota.active_pools.load(Ordering::Acquire),
            1,
            "rejected pool must not leak active_pools count"
        );

        // 恢复为真实记录字节后 drop p1，验证配额自动归零
        quota.total_bytes.store(4096, Ordering::Release);
        drop(p1);
        assert_eq!(quota.active_pools.load(Ordering::Acquire), 0);
        assert_eq!(quota.total_bytes.load(Ordering::Acquire), 0);
    }

    #[test]
    fn per_client_shm_quota_isolates_abusive_client_from_healthy_client() {
        let global = Arc::new(ShmQuota::default());
        let client_a = Arc::new(ShmQuota::new(MAX_CLIENT_SHM_POOLS, MAX_CLIENT_SHM_BYTES));
        let client_b = Arc::new(ShmQuota::new(MAX_CLIENT_SHM_POOLS, MAX_CLIENT_SHM_BYTES));

        let mut pools_a = Vec::new();
        for _ in 0..MAX_CLIENT_SHM_POOLS {
            let fd = make_memfd(&[0u8; 4096]);
            pools_a.push(
                ShmPoolData::new_with_shm(
                    fd,
                    4096,
                    None,
                    Some(Arc::clone(&global)),
                    Some(Arc::clone(&client_a)),
                )
                .expect("client A within per-client pool cap"),
            );
        }
        // 客户端 A 超出单客户端池上限必须被拒绝，且不得泄漏全局计数
        let fd_a_extra = make_memfd(&[0u8; 4096]);
        assert!(
            ShmPoolData::new_with_shm(
                fd_a_extra,
                4096,
                None,
                Some(Arc::clone(&global)),
                Some(Arc::clone(&client_a)),
            )
            .is_err(),
            "client A exceeding MAX_CLIENT_SHM_POOLS must be rejected"
        );
        assert_eq!(global.active_pools.load(Ordering::Acquire), MAX_CLIENT_SHM_POOLS);

        // 正常客户端 B 仍可顺利分配池，不受 A 影响！
        let fd_b = make_memfd(&[0x77u8; 4096]);
        let pool_b = ShmPoolData::new_with_shm(
            fd_b,
            4096,
            None,
            Some(Arc::clone(&global)),
            Some(Arc::clone(&client_b)),
        )
        .expect("healthy client B must remain unaffected by abusive client A");
        assert_eq!(client_b.active_pools.load(Ordering::Acquire), 1);
        assert_eq!(
            global.active_pools.load(Ordering::Acquire),
            MAX_CLIENT_SHM_POOLS + 1
        );

        drop(pools_a);
        drop(pool_b);
        assert_eq!(global.active_pools.load(Ordering::Acquire), 0);
        assert_eq!(global.total_bytes.load(Ordering::Acquire), 0);
        assert_eq!(client_a.active_pools.load(Ordering::Acquire), 0);
        assert_eq!(client_b.active_pools.load(Ordering::Acquire), 0);
    }

    #[test]
    fn shm_sealed_shrink_check_and_high_contention_sigbus_slot_release_ordering() {
        use std::io::Write;
        use std::os::unix::io::FromRawFd;

        // 1. 校验带 MFD_ALLOW_SEALING + F_SEAL_SHRINK 的 memfd 可走合法快路径，
        //    以及截断后才追加 F_SEAL_SHRINK 的 memfd（文件长度 < size）会被直接拒绝！
        let raw_ok = unsafe {
            libc::memfd_create(
                c"lg-sealed-ok".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        assert!(raw_ok >= 0);
        let mut f_ok = unsafe { std::fs::File::from_raw_fd(raw_ok) };
        f_ok.write_all(&[0x3Cu8; 8192]).unwrap();
        assert_eq!(
            unsafe { libc::fcntl(f_ok.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK) },
            0
        );
        let pool_ok = ShmPoolData::new(OwnedFd::from(f_ok), 8192).expect("sealed valid memfd");
        let px = pool_ok
            .copy_pixels_into(0, 64 * 4, 64, 32, Vec::new())
            .expect("sealed fast-path copy");
        assert_eq!(px.len(), 8192);
        assert!(px.iter().all(|&b| b == 0x3C));

        let raw_short = unsafe {
            libc::memfd_create(
                c"lg-sealed-short".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        assert!(raw_short >= 0);
        assert_eq!(
            unsafe { libc::fcntl(raw_short, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK) },
            0
        );
        let short_fd = unsafe { OwnedFd::from_raw_fd(raw_short) };
        assert!(
            ShmPoolData::new(short_fd, 4096).is_err(),
            "0-byte sealed memfd must be rejected when size=4096"
        );

        // 2. 高并发快速抢占/释放 SIGBUS 槽位压测（含真实截断 SIGBUS 触发并发混跑），验证 3 步 Drop 释放序绝不破坏并发线程的 end/tripped
        let mut threads = Vec::new();
        for tid in 0..32usize {
            threads.push(std::thread::spawn(move || {
                for iter in 0..40usize {
                    if iter % 10 == 0 && tid % 4 == 0 {
                        let fd = make_memfd(&[0x5Au8; 8192]);
                        let trunc = fd.try_clone().unwrap();
                        let pool = ShmPoolData::new(fd, 8192).unwrap();
                        assert_eq!(unsafe { libc::ftruncate(trunc.as_raw_fd(), 0) }, 0);
                        assert_eq!(
                            pool.copy_pixels_into(0, 32 * 4, 32, 32, Vec::new()),
                            Err(ShmCopyError::TruncatedSigbus)
                        );
                    } else {
                        let data = [tid as u8; 512];
                        let res = with_sigbus_guard(data.as_ptr(), data.len(), || {
                            data.iter().map(|&b| b as usize).sum::<usize>()
                        });
                        assert_eq!(res, Ok(512 * tid));
                    }
                }
            }));
        }
        for t in threads {
            t.join().expect("concurrent SIGBUS guard stress thread panicked");
        }
    }

    #[cfg(unix)]
    #[test]
    fn surface_damage_overflow_at_hidpi_scale_does_not_double_multiply() {
        use std::os::unix::io::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer as c_buf, wl_compositor as c_comp, wl_registry as c_registry,
            wl_shm as c_shm, wl_shm_pool as c_pool, wl_surface as c_surface,
        };
        use wayland_client::{Connection, Dispatch as CDispatch, QueueHandle};

        #[derive(Default)]
        struct DamageClient {
            compositor: Option<c_comp::WlCompositor>,
            shm: Option<c_shm::WlShm>,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for DamageClient {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "wl_compositor" && state.compositor.is_none() {
                        state.compositor = Some(reg.bind(name, version.min(4), qh, ()));
                    } else if interface == "wl_shm" && state.shm.is_none() {
                        state.shm = Some(reg.bind(name, 1, qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_comp::WlCompositor, ()> for DamageClient {
            fn event(_: &mut Self, _: &c_comp::WlCompositor, _: c_comp::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_surface::WlSurface, ()> for DamageClient {
            fn event(_: &mut Self, _: &c_surface::WlSurface, _: c_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_shm::WlShm, ()> for DamageClient {
            fn event(_: &mut Self, _: &c_shm::WlShm, _: c_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_pool::WlShmPool, ()> for DamageClient {
            fn event(_: &mut Self, _: &c_pool::WlShmPool, _: c_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_buf::WlBuffer, ()> for DamageClient {
            fn event(_: &mut Self, _: &c_buf::WlBuffer, _: c_buf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        let dir = tempfile::Builder::new()
            .prefix("lg-wl-dmg-")
            .tempdir()
            .expect("tempdir");
        let mut server = WaylandCompositorServer::start(dir.path(), "wayland-dmg-0", 1280, 720)
            .expect("start server");
        let stream = UnixStream::connect(&server.socket_path).expect("connect");
        let conn = Connection::from_socket(stream).expect("conn");
        let mut eq = conn.new_event_queue::<DamageClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = DamageClient::default();

        conn.flush().unwrap();
        for _ in 0..10 {
            server.poll_once().unwrap();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(&mut client);
            if client.compositor.is_some() && client.shm.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let surf = client
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&qh, ());
        let fd = make_memfd(&vec![0xFFu8; 16 * 16 * 4]);
        let pool = client
            .shm
            .as_ref()
            .expect("shm")
            .create_pool(fd.as_fd(), 16 * 16 * 4, &qh, ());
        let buf = pool.create_buffer(0, 16, 16, 16 * 4, c_shm::Format::Argb8888, &qh, ());
        // 设置 HiDPI buffer_scale=2 并发送超过 64 个 wl_surface.damage 触发溢出收敛
        surf.set_buffer_scale(2);
        surf.attach(Some(&buf), 0, 0);
        for i in 0..(MAX_PENDING_DAMAGE_RECTS + 10) {
            surf.damage(i as i32, 0, 10, 10);
        }
        surf.commit();
        conn.flush().unwrap();
        for _ in 0..10 {
            server.poll_once().unwrap();
            if !server.state.underlay_damage.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // 验证收敛为单枚精确物理整帧脏区 (1280x720)，绝未被重复乘以 scale=2 变成 2560x1440！
        assert_eq!(server.state.underlay_damage.len(), 1);
        assert_eq!(
            server.state.underlay_damage[0],
            PhysicalRect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            }
        );
    }

    #[test]
    fn dmabuf_params_validation_rejects_unsupported_flags_and_mismatched_modifiers() {
        use crate::dmabuf::{DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};

        // 非零 flags（例如 Y_INVERT = 1）必须拒绝
        let p_flags = DmaBufParamsState::default();
        lock_or_recover(&p_flags.planes).push(DmaBufPlane {
            fd: make_memfd(&[0u8; 4096]),
            plane_idx: 0,
            offset: 0,
            stride: 64 * 4,
            modifier: DRM_FORMAT_MOD_LINEAR,
        });
        assert_eq!(
            validate_dmabuf_params(&p_flags, 64, 16, DRM_FORMAT_ARGB8888, 1)
                .unwrap_err()
                .0,
            zwp_linux_buffer_params_v1::Error::InvalidFormat
        );

        // 多平面 modifier 不一致必须拒绝
        let p_mod = DmaBufParamsState::default();
        {
            let mut planes = lock_or_recover(&p_mod.planes);
            planes.push(DmaBufPlane {
                fd: make_memfd(&[0u8; 4096]),
                plane_idx: 0,
                offset: 0,
                stride: 64 * 4,
                modifier: DRM_FORMAT_MOD_LINEAR,
            });
            planes.push(DmaBufPlane {
                fd: make_memfd(&[0u8; 4096]),
                plane_idx: 1,
                offset: 0,
                stride: 64 * 4,
                modifier: 0x1234,
            });
        }
        assert_eq!(
            validate_dmabuf_params(&p_mod, 64, 16, DRM_FORMAT_ARGB8888, 0)
                .unwrap_err()
                .0,
            zwp_linux_buffer_params_v1::Error::InvalidFormat
        );
    }

    #[cfg(unix)]
    #[test]
    fn wayland_server_rejects_symlink_runtime_dir_and_cleans_lock_file_on_drop() {
        let base = tempfile::Builder::new()
            .prefix("lg-wl-sec-")
            .tempdir()
            .expect("create tempdir");
        let real_dir = base.path().join("real");
        let link_dir = base.path().join("link");
        std::fs::create_dir_all(&real_dir).expect("mkdir real");
        std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink");

        assert!(
            WaylandCompositorServer::start(&link_dir, "wayland-bad-0", 320, 200).is_err(),
            "symlink runtime_dir must be rejected"
        );
        assert!(
            WaylandCompositorServer::start(Path::new("/tmp"), "wayland-bad-1", 320, 200).is_err(),
            "shared /tmp runtime_dir must be rejected"
        );

        let srv = WaylandCompositorServer::start(&real_dir, "wayland-ok-0", 320, 200)
            .expect("start server in secure dir");
        let sock_path = srv.socket_path.clone();
        let lock_path = srv.lock_path.clone();
        assert!(sock_path.exists());
        drop(srv);
        assert!(!sock_path.exists(), "socket_path must be removed on Drop");
        assert!(!lock_path.exists(), "lock_path must be removed on Drop");
    }

    #[cfg(unix)]
    #[test]
    fn hidpi_buffer_scale_propagates_to_committed_frame_logical_size() {
        use harness_glass_protocol::client::{z_glass_shell_v1 as c_gshell, z_glass_surface_v1 as c_gsurf};
        use std::os::unix::io::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer as c_buf, wl_compositor as c_comp, wl_registry as c_registry,
            wl_shm as c_shm, wl_shm_pool as c_pool, wl_surface as c_surface,
        };
        use wayland_client::{Connection, Dispatch as CDispatch, QueueHandle};

        #[derive(Default)]
        struct HiDpiClient {
            compositor: Option<c_comp::WlCompositor>,
            shm: Option<c_shm::WlShm>,
            glass_shell: Option<c_gshell::ZGlassShellV1>,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for HiDpiClient {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "wl_compositor" && state.compositor.is_none() {
                        state.compositor = Some(reg.bind(name, version.min(4), qh, ()));
                    } else if interface == "wl_shm" && state.shm.is_none() {
                        state.shm = Some(reg.bind(name, 1, qh, ()));
                    } else if interface == "z_glass_shell_v1" && state.glass_shell.is_none() {
                        state.glass_shell = Some(reg.bind(name, version.min(3), qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_comp::WlCompositor, ()> for HiDpiClient {
            fn event(_: &mut Self, _: &c_comp::WlCompositor, _: c_comp::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_surface::WlSurface, ()> for HiDpiClient {
            fn event(_: &mut Self, _: &c_surface::WlSurface, _: c_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_shm::WlShm, ()> for HiDpiClient {
            fn event(_: &mut Self, _: &c_shm::WlShm, _: c_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_pool::WlShmPool, ()> for HiDpiClient {
            fn event(_: &mut Self, _: &c_pool::WlShmPool, _: c_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_buf::WlBuffer, ()> for HiDpiClient {
            fn event(_: &mut Self, _: &c_buf::WlBuffer, _: c_buf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gshell::ZGlassShellV1, ()> for HiDpiClient {
            fn event(_: &mut Self, _: &c_gshell::ZGlassShellV1, _: c_gshell::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gsurf::ZGlassSurfaceV1, ()> for HiDpiClient {
            fn event(_: &mut Self, _: &c_gsurf::ZGlassSurfaceV1, _: c_gsurf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        let dir = tempfile::Builder::new()
            .prefix("lg-wl-hidpi-")
            .tempdir()
            .expect("tempdir");
        let mut server = WaylandCompositorServer::start(dir.path(), "wayland-hidpi-0", 2372, 1624)
            .expect("start server");
        let stream = UnixStream::connect(&server.socket_path).expect("connect");
        let conn = Connection::from_socket(stream).expect("conn");
        let mut eq = conn.new_event_queue::<HiDpiClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = HiDpiClient::default();

        conn.flush().unwrap();
        for _ in 0..10 {
            server.poll_once().unwrap();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(&mut client);
            if client.compositor.is_some()
                && client.shm.is_some()
                && client.glass_shell.is_some()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let surf = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let _gs = client
            .glass_shell
            .as_ref()
            .unwrap()
            .get_glass_surface(&surf, &qh, ());
        // 模拟 2x HiDPI 物理像素缓冲区 640x400 + set_buffer_scale(2) -> 逻辑尺寸 320x200
        let (pw, ph) = (640i32, 400i32);
        let fd = make_memfd(&vec![0xCCu8; (pw * ph * 4) as usize]);
        let pool = client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(fd.as_fd(), pw * ph * 4, &qh, ());
        let buf = pool.create_buffer(0, pw, ph, pw * 4, c_shm::Format::Argb8888, &qh, ());
        surf.set_buffer_scale(2);
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        conn.flush().unwrap();

        for _ in 0..15 {
            server.poll_once().unwrap();
            if server.state.latest_frame.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let frame = server
            .state
            .latest_frame
            .as_ref()
            .expect("CommittedFrame must be recorded");
        assert_eq!(frame.width, 640);
        assert_eq!(frame.height, 400);
        assert_eq!(frame.buffer_scale, 2);
        assert_eq!(frame.logical_size(), (320, 200));
    }

    #[cfg(unix)]
    #[test]
    fn wayland_v4_inner_surface_depth_and_role_exclusion() {
        use harness_glass_protocol::client::{z_glass_shell_v1 as c_gshell, z_glass_surface_v1 as c_gsurf};
        use std::os::unix::io::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer as c_buf, wl_compositor as c_comp, wl_registry as c_registry,
            wl_shm as c_shm, wl_shm_pool as c_pool, wl_surface as c_surface,
        };
        use wayland_client::{Connection, Dispatch as CDispatch, Proxy, QueueHandle};

        #[derive(Default)]
        struct V4Client {
            compositor: Option<c_comp::WlCompositor>,
            shm: Option<c_shm::WlShm>,
            glass_shell: Option<c_gshell::ZGlassShellV1>,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for V4Client {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "wl_compositor" && state.compositor.is_none() {
                        state.compositor = Some(reg.bind(name, version.min(4), qh, ()));
                    } else if interface == "wl_shm" && state.shm.is_none() {
                        state.shm = Some(reg.bind(name, 1, qh, ()));
                    } else if interface == "z_glass_shell_v1" && state.glass_shell.is_none() {
                        state.glass_shell = Some(reg.bind(name, version.min(4), qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_comp::WlCompositor, ()> for V4Client {
            fn event(_: &mut Self, _: &c_comp::WlCompositor, _: c_comp::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_surface::WlSurface, ()> for V4Client {
            fn event(_: &mut Self, _: &c_surface::WlSurface, _: c_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_shm::WlShm, ()> for V4Client {
            fn event(_: &mut Self, _: &c_shm::WlShm, _: c_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_pool::WlShmPool, ()> for V4Client {
            fn event(_: &mut Self, _: &c_pool::WlShmPool, _: c_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_buf::WlBuffer, ()> for V4Client {
            fn event(_: &mut Self, _: &c_buf::WlBuffer, _: c_buf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gshell::ZGlassShellV1, ()> for V4Client {
            fn event(_: &mut Self, _: &c_gshell::ZGlassShellV1, _: c_gshell::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gsurf::ZGlassSurfaceV1, ()> for V4Client {
            fn event(_: &mut Self, _: &c_gsurf::ZGlassSurfaceV1, _: c_gsurf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        let dir = tempfile::Builder::new()
            .prefix("lg-wl-v4-")
            .tempdir()
            .expect("tempdir");
        let mut server = WaylandCompositorServer::start(dir.path(), "wayland-v4-0", 320, 200)
            .expect("start server");
        let stream = UnixStream::connect(&server.socket_path).expect("connect");
        let conn = Connection::from_socket(stream).expect("conn");
        let mut eq = conn.new_event_queue::<V4Client>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = V4Client::default();

        conn.flush().unwrap();
        for _ in 0..10 {
            server.poll_once().unwrap();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(&mut client);
            if client.compositor.is_some()
                && client.shm.is_some()
                && client.glass_shell.is_some()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let gs_global = client.glass_shell.as_ref().unwrap();
        assert_eq!(gs_global.version(), 4, "z_glass_shell_v1 must negotiate v4");

        let comp = client.compositor.as_ref().unwrap();
        let shm = client.shm.as_ref().unwrap();
        let inner_surf = comp.create_surface(&qh, ());
        let overlay_surf = comp.create_surface(&qh, ());
        let gsurf = gs_global.get_glass_surface(&overlay_surf, &qh, ());
        gsurf.set_inner_surface(Some(&inner_surf));

        let (w, h) = (160i32, 100i32);
        let mut inner_bytes = vec![0u8; (w * h * 4) as usize];
        inner_bytes[0..4].copy_from_slice(&[0x11, 0x22, 0xEE, 0xFF]);
        let fd_in = make_memfd(&inner_bytes);
        let pool_in = shm.create_pool(fd_in.as_fd(), w * h * 4, &qh, ());
        let buf_in = pool_in.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh, ());
        inner_surf.attach(Some(&buf_in), 0, 0);
        inner_surf.commit();

        let fd_ov = make_memfd(&vec![0u8; (w * h * 4) as usize]);
        let pool_ov = shm.create_pool(fd_ov.as_fd(), w * h * 4, &qh, ());
        let buf_ov = pool_ov.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh, ());
        gsurf.clear_panels();
        gsurf.add_panel(20.0, 20.0, 120.0, 60.0, 16.0, 3.0, 28.0, 32.0, 0xFFFFFF40, 1.1, 0.0, 12.0, 0.2);
        gsurf.set_last_inner_depth(0.55);
        overlay_surf.attach(Some(&buf_ov), 0, 0);
        overlay_surf.commit();
        conn.flush().unwrap();

        for _ in 0..15 {
            server.poll_once().unwrap();
            if server.state.latest_frame.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let frame = server
            .state
            .latest_frame
            .as_ref()
            .expect("CommittedFrame must be recorded");
        assert!(frame.inner_seq > 0, "inner_seq must advance after inner commit");
        assert_eq!(frame.inner_width, 160);
        assert_eq!(frame.inner_height, 100);
        let inner_px = frame.inner_bgra.as_ref().expect("inner_bgra must be populated");
        assert_eq!(&inner_px[0..4], &[0x11, 0x22, 0xEE, 0xFF]);
        assert_eq!(frame.glass_instances.len(), 1);
        let packed = frame.glass_instances[0].optics[0];
        assert!(
            (packed - 0.55).abs() < 0.01,
            "inner_depth=0.55 must round-trip through wl_fixed into optics[0], got {packed}"
        );

        // 卸载夹层表面：set_inner_surface(None) 必须清空 latest_frame.inner_bgra
        gsurf.set_inner_surface(None);
        conn.flush().unwrap();
        for _ in 0..10 {
            server.poll_once().unwrap();
            if server
                .state
                .latest_frame
                .as_ref()
                .is_some_and(|f| f.inner_bgra.is_none())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            server.state.latest_frame.as_ref().unwrap().inner_bgra.is_none(),
            "set_inner_surface(None) must clear inner_bgra"
        );

        // 角色冲突：试图把已绑定 GlassOverlay 角色的 overlay_surf 绑定为 inner_surface 必须触发协议错误
        gsurf.set_inner_surface(Some(&overlay_surf));
        conn.flush().unwrap();
        for _ in 0..10 {
            server.poll_once().unwrap();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            if conn.protocol_error().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            conn.protocol_error().is_some(),
            "binding overlay surface as inner_surface must raise Wayland protocol error"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cross_client_set_inner_surface_cannot_hijack_or_clear_active_surface() {
        use harness_glass_protocol::client::{
            z_glass_shell_v1 as c_gshell, z_glass_surface_v1 as c_gsurf,
        };
        use std::os::unix::io::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer as c_buf, wl_compositor as c_comp, wl_registry as c_registry,
            wl_shm as c_shm, wl_shm_pool as c_pool, wl_surface as c_surface,
        };
        use wayland_client::{Connection, Dispatch as CDispatch, QueueHandle};

        #[derive(Default)]
        struct IsoClient {
            compositor: Option<c_comp::WlCompositor>,
            shm: Option<c_shm::WlShm>,
            glass_shell: Option<c_gshell::ZGlassShellV1>,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for IsoClient {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "wl_compositor" && state.compositor.is_none() {
                        state.compositor = Some(reg.bind(name, version.min(4), qh, ()));
                    } else if interface == "wl_shm" && state.shm.is_none() {
                        state.shm = Some(reg.bind(name, 1, qh, ()));
                    } else if interface == "z_glass_shell_v1" && state.glass_shell.is_none() {
                        state.glass_shell = Some(reg.bind(name, version.min(4), qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_comp::WlCompositor, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_comp::WlCompositor, _: c_comp::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_surface::WlSurface, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_surface::WlSurface, _: c_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_shm::WlShm, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_shm::WlShm, _: c_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_pool::WlShmPool, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_pool::WlShmPool, _: c_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_buf::WlBuffer, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_buf::WlBuffer, _: c_buf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gshell::ZGlassShellV1, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_gshell::ZGlassShellV1, _: c_gshell::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gsurf::ZGlassSurfaceV1, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_gsurf::ZGlassSurfaceV1, _: c_gsurf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        let dir = tempfile::Builder::new()
            .prefix("lg-wl-iso-")
            .tempdir()
            .expect("tempdir");
        let mut server = WaylandCompositorServer::start(dir.path(), "wayland-iso-0", 320, 200)
            .expect("start server");

        let connect = |srv: &mut WaylandCompositorServer| {
            let stream = UnixStream::connect(&srv.socket_path).expect("connect");
            let conn = Connection::from_socket(stream).expect("conn");
            let mut eq = conn.new_event_queue::<IsoClient>();
            let qh = eq.handle();
            let _reg = conn.display().get_registry(&qh, ());
            let mut st = IsoClient::default();
            conn.flush().unwrap();
            for _ in 0..12 {
                srv.poll_once().unwrap();
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq.dispatch_pending(&mut st);
                if st.compositor.is_some() && st.shm.is_some() && st.glass_shell.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            (conn, eq, qh, st)
        };

        let (conn_a, _eq_a, qh_a, client_a) = connect(&mut server);
        let (conn_b, _eq_b, qh_b, client_b) = connect(&mut server);

        // 客户端 A 建立活动玻璃窗口 + 夹层表面 (像素签名 [0xAA, 0xBB, 0xCC, 0xFF])
        let (w, h) = (64i32, 64i32);
        let inner_a = client_a.compositor.as_ref().unwrap().create_surface(&qh_a, ());
        let overlay_a = client_a.compositor.as_ref().unwrap().create_surface(&qh_a, ());
        let gsurf_a = client_a
            .glass_shell
            .as_ref()
            .unwrap()
            .get_glass_surface(&overlay_a, &qh_a, ());
        gsurf_a.set_inner_surface(Some(&inner_a));
        let mut bytes_a = vec![0u8; (w * h * 4) as usize];
        bytes_a[0..4].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xFF]);
        let fd_in_a = make_memfd(&bytes_a);
        let pool_in_a = client_a
            .shm
            .as_ref()
            .unwrap()
            .create_pool(fd_in_a.as_fd(), w * h * 4, &qh_a, ());
        let buf_in_a =
            pool_in_a.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh_a, ());
        inner_a.attach(Some(&buf_in_a), 0, 0);
        inner_a.commit();

        let fd_ov_a = make_memfd(&vec![0u8; (w * h * 4) as usize]);
        let pool_ov_a = client_a
            .shm
            .as_ref()
            .unwrap()
            .create_pool(fd_ov_a.as_fd(), w * h * 4, &qh_a, ());
        let buf_ov_a =
            pool_ov_a.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh_a, ());
        overlay_a.attach(Some(&buf_ov_a), 0, 0);
        overlay_a.commit();
        conn_a.flush().unwrap();

        for _ in 0..15 {
            server.poll_once().unwrap();
            if server.state.latest_frame.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let orig_inner_id = server
            .state
            .active_inner_surface
            .as_ref()
            .expect("client A inner surface active")
            .id();
        assert_eq!(
            &server
                .state
                .latest_frame
                .as_ref()
                .unwrap()
                .inner_bgra
                .as_ref()
                .unwrap()[0..4],
            &[0xAA, 0xBB, 0xCC, 0xFF]
        );

        // 客户端 B（非活动窗口）尝试 set_inner_surface(None) 清空活动夹层，并尝试注入自身夹层 inner_b
        let overlay_b = client_b.compositor.as_ref().unwrap().create_surface(&qh_b, ());
        let inner_b = client_b.compositor.as_ref().unwrap().create_surface(&qh_b, ());
        let gsurf_b = client_b
            .glass_shell
            .as_ref()
            .unwrap()
            .get_glass_surface(&overlay_b, &qh_b, ());
        gsurf_b.set_inner_surface(None);
        gsurf_b.set_inner_surface(Some(&inner_b));
        let mut bytes_b = vec![0u8; (w * h * 4) as usize];
        bytes_b[0..4].copy_from_slice(&[0x10, 0x20, 0x30, 0xFF]);
        let fd_in_b = make_memfd(&bytes_b);
        let pool_in_b = client_b
            .shm
            .as_ref()
            .unwrap()
            .create_pool(fd_in_b.as_fd(), w * h * 4, &qh_b, ());
        let buf_in_b =
            pool_in_b.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh_b, ());
        inner_b.attach(Some(&buf_in_b), 0, 0);
        inner_b.commit();
        conn_b.flush().unwrap();

        for _ in 0..12 {
            server.poll_once().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // 断言客户端 A 的活动夹层与像素未被客户端 B 清除或劫持
        assert_eq!(
            server
                .state
                .active_inner_surface
                .as_ref()
                .expect("client A inner surface must stay active")
                .id(),
            orig_inner_id
        );
        assert_eq!(
            &server
                .state
                .latest_frame
                .as_ref()
                .unwrap()
                .inner_bgra
                .as_ref()
                .expect("client A inner_bgra must remain intact")[0..4],
            &[0xAA, 0xBB, 0xCC, 0xFF]
        );
    }

    #[cfg(unix)]
    #[test]
    fn destroying_active_inner_surface_clears_active_inner_and_frame_state() {
        use harness_glass_protocol::client::{
            z_glass_shell_v1 as c_gshell, z_glass_surface_v1 as c_gsurf,
        };
        use std::os::unix::io::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer as c_buf, wl_compositor as c_comp, wl_registry as c_registry,
            wl_shm as c_shm, wl_shm_pool as c_pool, wl_surface as c_surface,
        };
        use wayland_client::{Connection, Dispatch as CDispatch, QueueHandle};

        #[derive(Default)]
        struct DestroyClient {
            compositor: Option<c_comp::WlCompositor>,
            shm: Option<c_shm::WlShm>,
            glass_shell: Option<c_gshell::ZGlassShellV1>,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for DestroyClient {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "wl_compositor" && state.compositor.is_none() {
                        state.compositor = Some(reg.bind(name, version.min(4), qh, ()));
                    } else if interface == "wl_shm" && state.shm.is_none() {
                        state.shm = Some(reg.bind(name, 1, qh, ()));
                    } else if interface == "z_glass_shell_v1" && state.glass_shell.is_none() {
                        state.glass_shell = Some(reg.bind(name, version.min(4), qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_comp::WlCompositor, ()> for DestroyClient {
            fn event(_: &mut Self, _: &c_comp::WlCompositor, _: c_comp::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_surface::WlSurface, ()> for DestroyClient {
            fn event(_: &mut Self, _: &c_surface::WlSurface, _: c_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_shm::WlShm, ()> for DestroyClient {
            fn event(_: &mut Self, _: &c_shm::WlShm, _: c_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_pool::WlShmPool, ()> for DestroyClient {
            fn event(_: &mut Self, _: &c_pool::WlShmPool, _: c_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_buf::WlBuffer, ()> for DestroyClient {
            fn event(_: &mut Self, _: &c_buf::WlBuffer, _: c_buf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gshell::ZGlassShellV1, ()> for DestroyClient {
            fn event(_: &mut Self, _: &c_gshell::ZGlassShellV1, _: c_gshell::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gsurf::ZGlassSurfaceV1, ()> for DestroyClient {
            fn event(_: &mut Self, _: &c_gsurf::ZGlassSurfaceV1, _: c_gsurf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        let dir = tempfile::Builder::new()
            .prefix("lg-wl-destroy-")
            .tempdir()
            .expect("tempdir");
        let mut server = WaylandCompositorServer::start(dir.path(), "wayland-dst-0", 320, 200)
            .expect("start server");
        let stream = UnixStream::connect(&server.socket_path).expect("connect");
        let conn = Connection::from_socket(stream).expect("conn");
        let mut eq = conn.new_event_queue::<DestroyClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = DestroyClient::default();
        conn.flush().unwrap();
        for _ in 0..12 {
            server.poll_once().unwrap();
            if let Some(g) = conn.prepare_read() {
                let _ = g.read();
            }
            let _ = eq.dispatch_pending(&mut client);
            if client.compositor.is_some()
                && client.shm.is_some()
                && client.glass_shell.is_some()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let (w, h) = (64i32, 64i32);
        let inner_surf = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let overlay_surf = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let gsurf = client
            .glass_shell
            .as_ref()
            .unwrap()
            .get_glass_surface(&overlay_surf, &qh, ());
        gsurf.set_inner_surface(Some(&inner_surf));
        let fd_in = make_memfd(&vec![0x55u8; (w * h * 4) as usize]);
        let pool_in = client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(fd_in.as_fd(), w * h * 4, &qh, ());
        let buf_in = pool_in.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh, ());
        inner_surf.attach(Some(&buf_in), 0, 0);
        inner_surf.commit();

        let fd_ov = make_memfd(&vec![0u8; (w * h * 4) as usize]);
        let pool_ov = client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(fd_ov.as_fd(), w * h * 4, &qh, ());
        let buf_ov = pool_ov.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh, ());
        overlay_surf.attach(Some(&buf_ov), 0, 0);
        overlay_surf.commit();
        conn.flush().unwrap();

        for _ in 0..15 {
            server.poll_once().unwrap();
            if server.state.latest_frame.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(server.state.active_inner_surface.is_some());
        assert!(server.state.latest_frame.as_ref().unwrap().inner_bgra.is_some());

        // 不先调 set_inner_surface(None)，直接 wl_surface.destroy() 销毁活动夹层表面
        inner_surf.destroy();
        conn.flush().unwrap();
        for _ in 0..15 {
            server.poll_once().unwrap();
            if server.state.active_inner_surface.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            server.state.active_inner_surface.is_none(),
            "wl_surface.destroy must clear active_inner_surface"
        );
        assert!(
            server.state.inner_bgra.is_none(),
            "wl_surface.destroy must clear CompositorState::inner_bgra"
        );
        assert!(
            server.state.latest_frame.as_ref().unwrap().inner_bgra.is_none(),
            "wl_surface.destroy must clear latest_frame.inner_bgra"
        );
    }

    #[cfg(unix)]
    #[test]
    fn inner_surface_shm_to_dmabuf_switch_clears_stale_bgra_and_releases_shm_buffer() {
        use harness_glass_protocol::client::{
            z_glass_shell_v1 as c_gshell, z_glass_surface_v1 as c_gsurf,
        };
        use std::os::unix::io::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer as c_buf, wl_compositor as c_comp, wl_registry as c_registry,
            wl_shm as c_shm, wl_shm_pool as c_pool, wl_surface as c_surface,
        };
        use wayland_client::{Connection, Dispatch as CDispatch, QueueHandle};
        use wayland_protocols::wp::linux_dmabuf::zv1::client::{
            zwp_linux_buffer_params_v1 as c_params, zwp_linux_dmabuf_v1 as c_dmabuf,
        };

        #[derive(Default)]
        struct SwitchClient {
            compositor: Option<c_comp::WlCompositor>,
            shm: Option<c_shm::WlShm>,
            glass_shell: Option<c_gshell::ZGlassShellV1>,
            dmabuf: Option<c_dmabuf::ZwpLinuxDmabufV1>,
            shm_inner_released: bool,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for SwitchClient {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "wl_compositor" && state.compositor.is_none() {
                        state.compositor = Some(reg.bind(name, version.min(4), qh, ()));
                    } else if interface == "wl_shm" && state.shm.is_none() {
                        state.shm = Some(reg.bind(name, 1, qh, ()));
                    } else if interface == "z_glass_shell_v1" && state.glass_shell.is_none() {
                        state.glass_shell = Some(reg.bind(name, version.min(4), qh, ()));
                    } else if interface == "zwp_linux_dmabuf_v1" && state.dmabuf.is_none() {
                        state.dmabuf = Some(reg.bind(name, version.min(3), qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_comp::WlCompositor, ()> for SwitchClient {
            fn event(_: &mut Self, _: &c_comp::WlCompositor, _: c_comp::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_surface::WlSurface, ()> for SwitchClient {
            fn event(_: &mut Self, _: &c_surface::WlSurface, _: c_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_shm::WlShm, ()> for SwitchClient {
            fn event(_: &mut Self, _: &c_shm::WlShm, _: c_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_pool::WlShmPool, ()> for SwitchClient {
            fn event(_: &mut Self, _: &c_pool::WlShmPool, _: c_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_buf::WlBuffer, bool> for SwitchClient {
            fn event(
                state: &mut Self,
                _: &c_buf::WlBuffer,
                ev: c_buf::Event,
                track_shm_inner: &bool,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if *track_shm_inner && matches!(ev, c_buf::Event::Release) {
                    state.shm_inner_released = true;
                }
            }
        }
        impl CDispatch<c_gshell::ZGlassShellV1, ()> for SwitchClient {
            fn event(_: &mut Self, _: &c_gshell::ZGlassShellV1, _: c_gshell::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gsurf::ZGlassSurfaceV1, ()> for SwitchClient {
            fn event(_: &mut Self, _: &c_gsurf::ZGlassSurfaceV1, _: c_gsurf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_dmabuf::ZwpLinuxDmabufV1, ()> for SwitchClient {
            fn event(_: &mut Self, _: &c_dmabuf::ZwpLinuxDmabufV1, _: c_dmabuf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_params::ZwpLinuxBufferParamsV1, ()> for SwitchClient {
            fn event(_: &mut Self, _: &c_params::ZwpLinuxBufferParamsV1, _: c_params::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        let dir = tempfile::Builder::new()
            .prefix("lg-wl-sw-")
            .tempdir()
            .expect("tempdir");
        let mut server = WaylandCompositorServer::start_with_dmabuf(
            dir.path(),
            "wayland-sw-0",
            320,
            200,
            true,
        )
        .expect("start server");
        let stream = UnixStream::connect(&server.socket_path).expect("connect");
        let conn = Connection::from_socket(stream).expect("conn");
        let mut eq = conn.new_event_queue::<SwitchClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = SwitchClient::default();
        conn.flush().unwrap();
        for _ in 0..12 {
            server.poll_once().unwrap();
            if let Some(g) = conn.prepare_read() {
                let _ = g.read();
            }
            let _ = eq.dispatch_pending(&mut client);
            if client.compositor.is_some()
                && client.shm.is_some()
                && client.glass_shell.is_some()
                && client.dmabuf.is_some()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let (w, h) = (64i32, 64i32);
        let inner_surf = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let overlay_surf = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let gsurf = client
            .glass_shell
            .as_ref()
            .unwrap()
            .get_glass_surface(&overlay_surf, &qh, ());
        gsurf.set_inner_surface(Some(&inner_surf));

        // Step 1: 先以 wl_shm 提交夹层 + overlay，建立活动帧
        let fd_in = make_memfd(&vec![0x77u8; (w * h * 4) as usize]);
        let pool_in = client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(fd_in.as_fd(), w * h * 4, &qh, ());
        let buf_in_shm =
            pool_in.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh, true);
        inner_surf.attach(Some(&buf_in_shm), 0, 0);
        inner_surf.commit();

        let fd_ov = make_memfd(&vec![0u8; (w * h * 4) as usize]);
        let pool_ov = client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(fd_ov.as_fd(), w * h * 4, &qh, ());
        let buf_ov = pool_ov.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, &qh, false);
        overlay_surf.attach(Some(&buf_ov), 0, 0);
        overlay_surf.commit();
        conn.flush().unwrap();

        for _ in 0..15 {
            server.poll_once().unwrap();
            if server.state.latest_frame.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(server.state.latest_frame.as_ref().unwrap().inner_bgra.is_some());

        // Step 2: 同一夹层表面切换至 DMA-BUF 提交
        let dmabuf_fd = make_memfd(&vec![0x99u8; (w * h * 4) as usize]);
        let params = client.dmabuf.as_ref().unwrap().create_params(&qh, ());
        params.add(dmabuf_fd.as_fd(), 0, 0, (w * 4) as u32, 0, 0);
        let buf_in_dma = params.create_immed(
            w,
            h,
            crate::dmabuf::DRM_FORMAT_ARGB8888,
            c_params::Flags::empty(),
            &qh,
            false,
        );
        inner_surf.attach(Some(&buf_in_dma), 0, 0);
        inner_surf.commit();
        conn.flush().unwrap();

        for _ in 0..15 {
            server.poll_once().unwrap();
            let _ = server.display.flush_clients();
            if let Some(g) = conn.prepare_read() {
                let _ = g.read();
            }
            let _ = eq.dispatch_pending(&mut client);
            if client.shm_inner_released
                && server
                    .state
                    .latest_frame
                    .as_ref()
                    .is_some_and(|f| f.inner_dmabuf.is_some())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            client.shm_inner_released,
            "switching inner_surface from wl_shm to DMA-BUF must release previous SHM wl_buffer"
        );
        assert!(
            server.state.inner_bgra.is_none(),
            "CompositorState::inner_bgra must be cleared on switch to DMA-BUF"
        );
        let frame = server.state.latest_frame.as_ref().unwrap();
        assert!(
            frame.inner_bgra.is_none(),
            "CommittedFrame::inner_bgra must be cleared on switch to DMA-BUF"
        );
        assert!(
            frame.inner_dmabuf.is_some(),
            "CommittedFrame::inner_dmabuf must be populated"
        );
    }

    #[cfg(unix)]
    #[test]
    fn multi_client_underlay_hijack_and_focus_stealing_are_blocked_and_shm_releases_immediately() {
        use harness_glass_protocol::client::{
            z_glass_shell_v1 as c_gshell, z_glass_surface_v1 as c_gsurf,
        };
        use std::os::unix::io::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{
            wl_buffer as c_buf, wl_compositor as c_comp, wl_keyboard as c_kb, wl_pointer as c_ptr,
            wl_registry as c_registry, wl_seat as c_seat, wl_shm as c_shm, wl_shm_pool as c_pool,
            wl_surface as c_surface,
        };
        use wayland_client::{Connection, Dispatch as CDispatch, QueueHandle};

        #[derive(Default)]
        struct IsoClient {
            compositor: Option<c_comp::WlCompositor>,
            shm: Option<c_shm::WlShm>,
            seat: Option<c_seat::WlSeat>,
            glass_shell: Option<c_gshell::ZGlassShellV1>,
            pointer: Option<c_ptr::WlPointer>,
            keyboard: Option<c_kb::WlKeyboard>,
            shm_releases: usize,
            pointer_events: usize,
            key_events: usize,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for IsoClient {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "wl_compositor" && state.compositor.is_none() {
                        state.compositor = Some(reg.bind(name, version.min(4), qh, ()));
                    } else if interface == "wl_shm" && state.shm.is_none() {
                        state.shm = Some(reg.bind(name, 1, qh, ()));
                    } else if interface == "wl_seat" && state.seat.is_none() {
                        let seat: c_seat::WlSeat = reg.bind(name, version.min(5), qh, ());
                        state.pointer = Some(seat.get_pointer(qh, ()));
                        state.keyboard = Some(seat.get_keyboard(qh, ()));
                        state.seat = Some(seat);
                    } else if interface == "z_glass_shell_v1" && state.glass_shell.is_none() {
                        state.glass_shell = Some(reg.bind(name, version.min(4), qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_comp::WlCompositor, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_comp::WlCompositor, _: c_comp::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_surface::WlSurface, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_surface::WlSurface, _: c_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_shm::WlShm, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_shm::WlShm, _: c_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_pool::WlShmPool, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_pool::WlShmPool, _: c_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_buf::WlBuffer, ()> for IsoClient {
            fn event(
                state: &mut Self,
                _: &c_buf::WlBuffer,
                ev: c_buf::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(ev, c_buf::Event::Release) {
                    state.shm_releases += 1;
                }
            }
        }
        impl CDispatch<c_seat::WlSeat, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_seat::WlSeat, _: c_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_ptr::WlPointer, ()> for IsoClient {
            fn event(
                state: &mut Self,
                _: &c_ptr::WlPointer,
                ev: c_ptr::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(ev, c_ptr::Event::Motion { .. } | c_ptr::Event::Enter { .. }) {
                    state.pointer_events += 1;
                }
            }
        }
        impl CDispatch<c_kb::WlKeyboard, ()> for IsoClient {
            fn event(
                state: &mut Self,
                _: &c_kb::WlKeyboard,
                ev: c_kb::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(ev, c_kb::Event::Key { .. }) {
                    state.key_events += 1;
                }
            }
        }
        impl CDispatch<c_gshell::ZGlassShellV1, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_gshell::ZGlassShellV1, _: c_gshell::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_gsurf::ZGlassSurfaceV1, ()> for IsoClient {
            fn event(_: &mut Self, _: &c_gsurf::ZGlassSurfaceV1, _: c_gsurf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        let dir = tempfile::Builder::new()
            .prefix("lg-wl-f01-")
            .tempdir()
            .expect("tempdir");
        let mut server =
            WaylandCompositorServer::start(dir.path(), "wayland-f01-0", 320, 200).expect("server");

        let connect = |path: &Path| {
            let stream = UnixStream::connect(path).expect("connect");
            let conn = Connection::from_socket(stream).expect("conn");
            let eq = conn.new_event_queue::<IsoClient>();
            let qh = eq.handle();
            let _reg = conn.display().get_registry(&qh, ());
            conn.flush().unwrap();
            (conn, eq, qh, IsoClient::default())
        };
        let (conn_a, mut eq_a, qh_a, mut client_a) = connect(&server.socket_path);
        let (conn_b, mut eq_b, qh_b, mut client_b) = connect(&server.socket_path);

        for _ in 0..16 {
            server.poll_once().unwrap();
            for (conn, eq, st) in [
                (&conn_a, &mut eq_a, &mut client_a),
                (&conn_b, &mut eq_b, &mut client_b),
            ] {
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq.dispatch_pending(st);
            }
            if client_a.glass_shell.is_some()
                && client_a.seat.is_some()
                && client_b.glass_shell.is_some()
                && client_b.seat.is_some()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let (w, h) = (32i32, 32i32);
        let make_solid_buf = |shm: &c_shm::WlShm, qh: &QueueHandle<IsoClient>, px: [u8; 4]| {
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                data.extend_from_slice(&px);
            }
            let fd = make_memfd(&data);
            let pool = shm.create_pool(fd.as_fd(), w * h * 4, qh, ());
            let buf = pool.create_buffer(0, w, h, w * 4, c_shm::Format::Argb8888, qh, ());
            (fd, pool, buf)
        };

        // 客户端 A 提交 Underlay + Glass Overlay 建立初始焦点
        let underlay_a = client_a.compositor.as_ref().unwrap().create_surface(&qh_a, ());
        let overlay_a = client_a.compositor.as_ref().unwrap().create_surface(&qh_a, ());
        let _gsurf_a = client_a
            .glass_shell
            .as_ref()
            .unwrap()
            .get_glass_surface(&overlay_a, &qh_a, ());
        let (_fdu_a, _pu_a, bu_a) =
            make_solid_buf(client_a.shm.as_ref().unwrap(), &qh_a, [0x11, 0x22, 0x33, 0xFF]);
        let (_fdo_a, _po_a, bo_a) =
            make_solid_buf(client_a.shm.as_ref().unwrap(), &qh_a, [0x44, 0x55, 0x66, 0xFF]);
        underlay_a.attach(Some(&bu_a), 0, 0);
        underlay_a.commit();
        overlay_a.attach(Some(&bo_a), 0, 0);
        overlay_a.commit();
        conn_a.flush().unwrap();

        for _ in 0..16 {
            server.poll_once().unwrap();
            let _ = server.display.flush_clients();
            if let Some(g) = conn_a.prepare_read() {
                let _ = g.read();
            }
            let _ = eq_a.dispatch_pending(&mut client_a);
            if server.state.latest_frame.is_some() && client_a.shm_releases >= 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // F-08：SHM 缓冲在单次 commit 拷贝完成后必须立即收到 wl_buffer.release
        assert_eq!(
            client_a.shm_releases, 2,
            "both underlay and overlay SHM buffers must be released immediately after CPU copy"
        );
        let active_a_id = server
            .state
            .active_surface
            .as_ref()
            .expect("client A active surface")
            .id();

        // 客户端 B 尝试：(1) 提交普通 wl_surface 覆盖 Underlay；(2) attach(None) 清空 Underlay；(3) 提交 Glass Overlay 抢占焦点
        let underlay_b = client_b.compositor.as_ref().unwrap().create_surface(&qh_b, ());
        let overlay_b = client_b.compositor.as_ref().unwrap().create_surface(&qh_b, ());
        let _gsurf_b = client_b
            .glass_shell
            .as_ref()
            .unwrap()
            .get_glass_surface(&overlay_b, &qh_b, ());
        let (_fdu_b, _pu_b, bu_b) =
            make_solid_buf(client_b.shm.as_ref().unwrap(), &qh_b, [0xEE, 0xDD, 0xCC, 0xFF]);
        let (_fdo_b, _po_b, bo_b) =
            make_solid_buf(client_b.shm.as_ref().unwrap(), &qh_b, [0x99, 0x88, 0x77, 0xFF]);
        underlay_b.attach(Some(&bu_b), 0, 0);
        underlay_b.commit();
        underlay_b.attach(None, 0, 0);
        underlay_b.commit();
        overlay_b.attach(Some(&bo_b), 0, 0);
        overlay_b.commit();
        conn_b.flush().unwrap();

        for _ in 0..12 {
            server.poll_once().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // 发送指针与键盘事件：只应路由给焦点客户端 A，客户端 B 不得窃取输入
        server.state.send_pointer_motion(100.0, 80.0);
        server.state.send_key(30, true);
        let _ = server.display.flush_clients();
        for _ in 0..12 {
            server.poll_once().unwrap();
            let _ = server.display.flush_clients();
            for (conn, eq, st) in [
                (&conn_a, &mut eq_a, &mut client_a),
                (&conn_b, &mut eq_b, &mut client_b),
            ] {
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq.dispatch_pending(st);
            }
            if client_a.pointer_events > 0 && client_a.key_events > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert_eq!(
            server.state.active_surface.as_ref().unwrap().id(),
            active_a_id,
            "background glass client commit must not steal active_surface focus"
        );
        let frame = server.state.latest_frame.as_ref().unwrap();
        assert_eq!(
            &frame.underlay_bgra.as_ref().expect("client A underlay intact")[0..4],
            &[0x11, 0x22, 0x33, 0xFF],
            "foreign client underlay commit/detach must not hijack or clear active underlay"
        );
        assert_eq!(
            &frame.bgra_pixels[0..4],
            &[0x44, 0x55, 0x66, 0xFF],
            "foreign client overlay commit must not overwrite active latest_frame"
        );
        assert!(client_a.pointer_events > 0 && client_a.key_events > 0);
        assert_eq!(
            client_b.pointer_events, 0,
            "unfocused client B must not receive pointer events"
        );
        assert_eq!(
            client_b.key_events, 0,
            "unfocused client B must not receive keyboard events"
        );
    }

    #[cfg(unix)]
    #[test]
    fn dmabuf_per_client_quota_blocks_fd_exhaustion_without_affecting_healthy_client() {
        use std::os::unix::io::AsFd;
        use std::os::unix::net::UnixStream;
        use wayland_client::protocol::{wl_buffer as c_buf, wl_registry as c_registry};
        use wayland_client::{Connection, Dispatch as CDispatch, QueueHandle};
        use wayland_protocols::wp::linux_dmabuf::zv1::client::{
            zwp_linux_buffer_params_v1 as c_params, zwp_linux_dmabuf_v1 as c_dmabuf,
        };

        #[derive(Default)]
        struct DmaClient {
            dmabuf: Option<c_dmabuf::ZwpLinuxDmabufV1>,
        }
        impl CDispatch<c_registry::WlRegistry, ()> for DmaClient {
            fn event(
                state: &mut Self,
                reg: &c_registry::WlRegistry,
                ev: c_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let c_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    if interface == "zwp_linux_dmabuf_v1" && state.dmabuf.is_none() {
                        state.dmabuf = Some(reg.bind(name, version.min(3), qh, ()));
                    }
                }
            }
        }
        impl CDispatch<c_dmabuf::ZwpLinuxDmabufV1, ()> for DmaClient {
            fn event(_: &mut Self, _: &c_dmabuf::ZwpLinuxDmabufV1, _: c_dmabuf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_params::ZwpLinuxBufferParamsV1, ()> for DmaClient {
            fn event(_: &mut Self, _: &c_params::ZwpLinuxBufferParamsV1, _: c_params::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl CDispatch<c_buf::WlBuffer, ()> for DmaClient {
            fn event(_: &mut Self, _: &c_buf::WlBuffer, _: c_buf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        let dir = tempfile::Builder::new()
            .prefix("lg-wl-f02-")
            .tempdir()
            .expect("tempdir");
        let mut server = WaylandCompositorServer::start_with_dmabuf(
            dir.path(),
            "wayland-f02-0",
            320,
            200,
            true,
        )
        .expect("server");

        let connect = |path: &Path| {
            let stream = UnixStream::connect(path).expect("connect");
            let conn = Connection::from_socket(stream).expect("conn");
            let eq = conn.new_event_queue::<DmaClient>();
            let qh = eq.handle();
            let _reg = conn.display().get_registry(&qh, ());
            conn.flush().unwrap();
            (conn, eq, qh, DmaClient::default())
        };
        let (conn_bad, mut eq_bad, qh_bad, mut bad) = connect(&server.socket_path);
        let (conn_ok, mut eq_ok, qh_ok, mut ok) = connect(&server.socket_path);

        for _ in 0..16 {
            server.poll_once().unwrap();
            for (conn, eq, st) in [
                (&conn_bad, &mut eq_bad, &mut bad),
                (&conn_ok, &mut eq_ok, &mut ok),
            ] {
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                let _ = eq.dispatch_pending(st);
            }
            if bad.dmabuf.is_some() && ok.dmabuf.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // 恶意客户端连续申请超出单客户端上限的 params（不销毁），必须触发协议断开而不影响健康客户端
        let mut leaked_params = Vec::new();
        for _ in 0..=(MAX_CLIENT_DMABUF_PARAMS + 2) {
            leaked_params.push(bad.dmabuf.as_ref().unwrap().create_params(&qh_bad, ()));
        }
        let _ = conn_bad.flush();
        let mut bad_killed = false;
        for _ in 0..20 {
            server.poll_once().unwrap();
            let _ = server.display.flush_clients();
            if let Some(g) = conn_bad.prepare_read() {
                if g.read().is_err() {
                    bad_killed = true;
                    break;
                }
            }
            if eq_bad.dispatch_pending(&mut bad).is_err() || conn_bad.protocol_error().is_some() {
                bad_killed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            bad_killed,
            "abusive client exceeding MAX_CLIENT_DMABUF_PARAMS must be disconnected"
        );
        drop(leaked_params);
        drop(conn_bad);

        // 健康客户端可以正常创建 DMA-BUF wl_buffer，并在销毁后彻底归还全部全局配额
        let fd = make_memfd(&vec![0x55u8; 64 * 64 * 4]);
        let params = ok.dmabuf.as_ref().unwrap().create_params(&qh_ok, ());
        params.add(fd.as_fd(), 0, 0, 64 * 4, 0, 0);
        let buf = params.create_immed(
            64,
            64,
            crate::dmabuf::DRM_FORMAT_ARGB8888,
            c_params::Flags::empty(),
            &qh_ok,
            (),
        );
        conn_ok.flush().unwrap();
        for _ in 0..10 {
            server.poll_once().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(conn_ok.protocol_error().is_none());
        assert_eq!(server.state.dmabuf_quota.active_buffers.load(Ordering::Acquire), 1);
        assert_eq!(server.state.dmabuf_quota.active_fds.load(Ordering::Acquire), 1);

        params.destroy();
        buf.destroy();
        conn_ok.flush().unwrap();
        for _ in 0..12 {
            server.poll_once().unwrap();
            if server.state.dmabuf_quota.active_params.load(Ordering::Acquire) == 0
                && server.state.dmabuf_quota.active_buffers.load(Ordering::Acquire) == 0
                && server.state.dmabuf_quota.active_fds.load(Ordering::Acquire) == 0
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(server.state.dmabuf_quota.active_params.load(Ordering::Acquire), 0);
        assert_eq!(server.state.dmabuf_quota.active_buffers.load(Ordering::Acquire), 0);
        assert_eq!(server.state.dmabuf_quota.active_fds.load(Ordering::Acquire), 0);
    }

    #[cfg(unix)]
    #[test]
    fn socket_name_validation_rejects_traversal_absolute_and_oversized_paths_without_deleting_files()
    {
        let root = tempfile::Builder::new()
            .prefix("lg-wl-f04-")
            .tempdir()
            .expect("tempdir");
        let runtime_dir = root.path().join("run");
        std::fs::create_dir_all(&runtime_dir).expect("mkdir");
        let victim_outside = root.path().join("victim");
        std::fs::write(&victim_outside, b"do-not-delete").expect("write victim");
        let regular_inside = runtime_dir.join("regular_file");
        std::fs::write(&regular_inside, b"keep-me").expect("write regular");

        let oversized = "a".repeat(120);
        let invalid_names = [
            "",
            ".",
            "..",
            "../victim",
            "/tmp/evil-socket",
            "sub/wayland-0",
            "wayland-0.lock",
            "bad\x01name",
            oversized.as_str(),
        ];
        for name in invalid_names {
            let err = WaylandCompositorServer::start(&runtime_dir, name, 320, 200)
                .err()
                .unwrap_or_else(|| panic!("expected invalid socket name '{name}' to fail"));
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::InvalidInput,
                "socket name '{name}' should fail with InvalidInput, got {err:?}"
            );
        }
        assert!(
            victim_outside.exists(),
            "victim file outside runtime_dir must never be deleted"
        );

        // 同目录下若存在同名普通文件而非 Unix socket，启动时也必须拒绝覆盖/删除
        let err_reg = WaylandCompositorServer::start(&runtime_dir, "regular_file", 320, 200)
            .err()
            .expect("refuse to delete non-socket regular file");
        assert_eq!(err_reg.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(
            regular_inside.exists(),
            "regular file inside runtime_dir must not be deleted as a stale socket"
        );
    }
}
