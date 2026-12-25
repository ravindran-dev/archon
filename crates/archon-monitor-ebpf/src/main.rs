//! eBPF programs monitoring a sandboxed AUR build's process tree.
//!
//! Scoping strategy: a dedicated cgroup, not PID-set propagation.
//! `archon` (running as root to load this program in the first place)
//! creates one cgroup per build and joins the sandboxed `bwrap` process to
//! it — from inside `bwrap`'s own `pre_exec`, before it runs a single
//! instruction; see `archon_sandbox::SandboxRunner::join_cgroup`'s doc
//! comment for why it has to happen there specifically. Every descendant
//! the build forks afterward inherits cgroup membership automatically —
//! the kernel does that propagation for free, correctly, with no
//! tracepoint bookkeeping on our side. Each probe just compares
//! `bpf_get_current_cgroup_id()` against the one target ID userspace wrote
//! into `TARGET_CGROUP`.
//!
//! Two real bugs were found getting here, both only via live testing on a
//! real kernel:
//!
//! 1. An earlier version tracked descendants itself via a
//!    `sched_process_fork` tracepoint and a `TRACKED_PIDS` map. That
//!    relied on guessed byte offsets into the tracepoint's raw format
//!    (this sandboxed user can't read
//!    `/sys/kernel/tracing/events/.../format` to confirm them), and the
//!    guess was wrong: fork propagation silently never fired, so only
//!    bwrap's own setup syscalls were ever observed.
//! 2. Switching to cgroups, the *first* implementation moved the spawned
//!    process into the target cgroup from the parent, right after
//!    `spawn()` returned. That raced `bwrap --unshare-pid`'s internal fork
//!    (it creates a new process to become PID 1 of the fresh namespace),
//!    which reliably won the race on this kernel — so the process that
//!    actually did all the build's work stayed in whatever cgroup the
//!    *invoking terminal* happened to be in, never the one the monitor was
//!    watching. Fixed by joining from inside `bwrap`'s own `pre_exec`
//!    instead, which closes the race entirely (nothing can run before it).
//!
//! Field offsets for the syscall tracepoints below are the well-known,
//! ABI-stable layout used throughout the eBPF ecosystem: every
//! `sys_enter_*` argument occupies a padded 8-byte slot (kernel's
//! `__field(long, ...)` via `include/trace/events/syscalls.h`) regardless
//! of the argument's actual C type width. The `openat` offset is confirmed
//! live (bug 2 above was diagnosed from its output); `execve`/`connect`
//! are unverified pending a live re-test with the `pre_exec` join fix,
//! since the untracked-worker-process bug meant no tracked process had
//! called either yet.

#![no_std]
#![no_main]
#![feature(core_intrinsics)]
#![allow(internal_features)]

use aya_ebpf::{
    helpers::{
        bpf_get_current_cgroup_id, bpf_get_current_comm, bpf_get_current_pid_tgid,
        bpf_ktime_get_ns, bpf_probe_read_user, bpf_probe_read_user_str_bytes,
    },
    macros::{map, tracepoint},
    maps::{Array, PerCpuArray, RingBuf},
    programs::TracePointContext,
};
use archon_monitor_common::{EventKind, SyscallEvent, PATH_LEN};

/// Single-entry map holding the cgroup ID of the build currently under
/// observation, written by userspace via [`aya::maps::Array`] before the
/// sandboxed process is moved into that cgroup. `0` means "no target set
/// yet" (cgroup ID 0 is never a real cgroup), so probes correctly no-op
/// before userspace finishes setup.
#[map]
static TARGET_CGROUP: Array<u64> = Array::with_max_entries(1, 0);

// Count each candidate even when the ring is full. Userspace compares
// the per-build delta with the number of valid records it consumed.
#[map]
static EVENTS_ATTEMPTED: PerCpuArray<u64> = PerCpuArray::with_max_entries(1, 0);

/// Events flow to userspace here. 256 KiB comfortably absorbs a burst of
/// `openat` calls (e.g. a `make -j` build) between userspace poll ticks.
#[map]
static EVENTS: RingBuf = RingBuf::with_byte_size(256 * 1024, 0);

#[inline(always)]
fn current_tgid() -> u32 {
    (bpf_get_current_pid_tgid() >> 32) as u32
}

#[inline(always)]
fn in_tracked_cgroup() -> bool {
    let Some(&target) = TARGET_CGROUP.get(0) else { return false };
    if target == 0 {
        return false;
    }
    (unsafe { bpf_get_current_cgroup_id() }) == target
}

// --- syscalls:sys_enter_execve — flag unexpected tools ---

#[tracepoint]
pub fn archon_sys_enter_execve(ctx: TracePointContext) -> u32 {
    match try_execve(ctx) {
        Ok(ret) | Err(ret) => ret,
    }
}

fn try_execve(ctx: TracePointContext) -> Result<u32, u32> {
    if !in_tracked_cgroup() {
        return Ok(0);
    }
    let tgid = current_tgid();
    // sys_enter_execve: filename (const char*) at offset 16.
    let filename_ptr: u64 = unsafe { ctx.read_at(16).map_err(|_| 0u32)? };
    emit_path_event(EventKind::Exec, tgid, filename_ptr as *const u8);
    Ok(0)
}

// --- syscalls:sys_enter_openat — flag writes outside srcdir/pkgdir ---
//
// Policy (which paths are "outside srcdir/pkgdir") is enforced in
// userspace against the resolved path, since that requires string
// comparison against the build's working directory that's awkward inside
// the verifier's constraints. The kernel side just reports every open the
// tracked tree performs; archon-monitor's policy engine does the judging.

#[tracepoint]
pub fn archon_sys_enter_openat(ctx: TracePointContext) -> u32 {
    match try_openat(ctx) {
        Ok(ret) | Err(ret) => ret,
    }
}

fn try_openat(ctx: TracePointContext) -> Result<u32, u32> {
    if !in_tracked_cgroup() {
        return Ok(0);
    }
    let tgid = current_tgid();
    // sys_enter_openat: dfd at 16, filename (const char*) at 24, flags at 32.
    let filename_ptr: u64 = unsafe { ctx.read_at(24).map_err(|_| 0u32)? };
    let flags: u64 = unsafe { ctx.read_at(32).map_err(|_| 0u32)? };
    with_reserved_event(EventKind::Open, tgid, |event| {
        event.open_flags = flags as u32;
        if let Ok(bytes) =
            unsafe { bpf_probe_read_user_str_bytes(filename_ptr as *const u8, &mut event.path) }
        {
            event.path_len = bytes.len().min(PATH_LEN) as u16;
        }
    });
    Ok(0)
}

// --- syscalls:sys_enter_connect — flag non-declared network egress ---

#[tracepoint]
pub fn archon_sys_enter_connect(ctx: TracePointContext) -> u32 {
    match try_connect(ctx) {
        Ok(ret) | Err(ret) => ret,
    }
}

fn try_connect(ctx: TracePointContext) -> Result<u32, u32> {
    if !in_tracked_cgroup() {
        return Ok(0);
    }
    let tgid = current_tgid();
    // sys_enter_connect: uservaddr (struct sockaddr*) at offset 24.
    let sockaddr_ptr: u64 = unsafe { ctx.read_at(24).map_err(|_| 0u32)? };
    if sockaddr_ptr == 0 {
        return Ok(0);
    }
    // struct sockaddr_in: sa_family (u16) at 0, port (u16, network order)
    // at 2, addr (u32, network order) at 4. Non-AF_INET sockaddrs are
    // skipped — Phase 3 scope is IPv4 TCP/UDP source verification.
    const AF_INET: u16 = 2;
    let family: u16 = unsafe {
        bpf_probe_read_user(sockaddr_ptr as *const u16).map_err(|_| 0u32)?
    };
    if family != AF_INET {
        return Ok(0);
    }
    let port_be: u16 = unsafe {
        bpf_probe_read_user((sockaddr_ptr + 2) as *const u16).map_err(|_| 0u32)?
    };
    let addr_be: u32 = unsafe {
        bpf_probe_read_user((sockaddr_ptr + 4) as *const u32).map_err(|_| 0u32)?
    };

    with_reserved_event(EventKind::Connect, tgid, |event| {
        event.addr_v4 = addr_be;
        event.port = u16::from_be(port_be);
    });
    Ok(0)
}

/// Shared tail for Exec/Open: read the user-space path string directly
/// into the reserved ring buffer slot.
fn emit_path_event(kind: EventKind, tgid: u32, path_ptr: *const u8) {
    with_reserved_event(kind, tgid, |event| {
        if let Ok(bytes) = unsafe { bpf_probe_read_user_str_bytes(path_ptr, &mut event.path) } {
            event.path_len = bytes.len().min(PATH_LEN) as u16;
        }
    });
}

/// Reserves a ring buffer slot, zero-initializes it (a cheap constant
/// write — not a stack copy of the whole event) and fills common fields,
/// then hands the caller a direct `&mut SyscallEvent` pointing into ring
/// buffer memory for kind-specific fields. This keeps the ~280-byte
/// `SyscallEvent` (dominated by the 256-byte path buffer) off the eBPF
/// stack entirely, which is capped at 512 bytes per frame by the verifier.
fn with_reserved_event(kind: EventKind, tgid: u32, fill: impl FnOnce(&mut SyscallEvent)) {
    if let Some(counter) = EVENTS_ATTEMPTED.get_ptr_mut(0) {
        unsafe {
            core::intrinsics::atomic_xadd::<u64, u64, { core::intrinsics::AtomicOrdering::Relaxed }>(
                counter, 1,
            );
        }
    }
    let Some(mut entry) = EVENTS.reserve::<SyscallEvent>(0) else {
        return;
    };
    let event = entry.write(SyscallEvent::zeroed(kind));
    event.pid = tgid;
    event.timestamp_ns = unsafe { bpf_ktime_get_ns() };
    if let Ok(comm) = bpf_get_current_comm() {
        event.comm = comm;
    }
    fill(event);
    entry.submit(0);
}

// The kernel's BPF loader reads this ELF section to decide whether
// GPL-only helpers (several of the tracing helpers used above are)
// may be called. This is a raw kernel-ABI requirement, not an aya API.
#[no_mangle]
#[link_section = "license"]
pub static LICENSE: [u8; 4] = *b"GPL\0";

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}
