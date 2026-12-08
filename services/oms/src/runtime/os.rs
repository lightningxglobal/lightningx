pub(super) fn raise_nofile_limit() {
    let target = std::env::var("NOFILE_LIMIT")
        .ok()
        .and_then(|s| s.parse::<libc::rlim_t>().ok())
        .unwrap_or(262_144);

    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            tracing::warn!(
                "getrlimit(RLIMIT_NOFILE) failed: {}",
                std::io::Error::last_os_error()
            );
            return;
        }

        if limit.rlim_cur >= target {
            tracing::info!(
                "RLIMIT_NOFILE already sufficient: soft={} hard={}",
                limit.rlim_cur,
                limit.rlim_max
            );
            return;
        }

        let new_soft = target.min(limit.rlim_max);
        let new_limit = libc::rlimit {
            rlim_cur: new_soft,
            rlim_max: limit.rlim_max,
        };
        if libc::setrlimit(libc::RLIMIT_NOFILE, &new_limit) != 0 {
            tracing::warn!(
                "setrlimit(RLIMIT_NOFILE) failed: target={} soft={} hard={} error={}",
                target,
                limit.rlim_cur,
                limit.rlim_max,
                std::io::Error::last_os_error()
            );
            return;
        }

        tracing::info!(
            "raised RLIMIT_NOFILE: soft {} -> {} hard={}",
            limit.rlim_cur,
            new_soft,
            limit.rlim_max
        );
    }
}

/// glibc's mmap threshold for the OMS: blocks up to this size come from the
/// malloc arenas, never from their own mmap.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const MMAP_THRESHOLD: libc::c_int = 32 << 20;
/// Free memory at the top of an arena is returned to the kernel only past this.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const TRIM_THRESHOLD: libc::c_int = 64 << 20;

/// True when the operator's `GLIBC_TUNABLES` already sets the mmap or the
/// trim threshold; the OMS then leaves both to it.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
fn tunables_set_malloc_thresholds(tunables: Option<&str>) -> bool {
    tunables.is_some_and(|value| {
        value.split(':').any(|tunable| {
            tunable.starts_with("glibc.malloc.mmap_threshold=")
                || tunable.starts_with("glibc.malloc.trim_threshold=")
        })
    })
}

/// Pins glibc malloc's mmap and trim thresholds (32 MiB / 64 MiB). Must run
/// before any thread starts. With glibc's default dynamic threshold every
/// growth of a large map is a fresh mmap and its old table a munmap, and
/// each munmap sends TLB-shootdown IPIs to every spinning OMS core; pinning
/// the thresholds (which also turns the dynamic adjustment off) removed the
/// OPEN-latency regression in docs/perf/2026-12-06-open-tail-cause.md §3.5.
/// Returns whether both thresholds were set by this call.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(super) fn pin_malloc_thresholds() -> bool {
    if tunables_set_malloc_thresholds(std::env::var("GLIBC_TUNABLES").ok().as_deref()) {
        tracing::info!("GLIBC_TUNABLES sets a malloc threshold; leaving malloc thresholds to it");
        return false;
    }
    // SAFETY: mallopt only changes allocator parameters; no thread runs yet.
    let mmap_ok = unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, MMAP_THRESHOLD) } == 1;
    let trim_ok = unsafe { libc::mallopt(libc::M_TRIM_THRESHOLD, TRIM_THRESHOLD) } == 1;
    if mmap_ok && trim_ok {
        tracing::info!(
            "malloc thresholds pinned: mmap {MMAP_THRESHOLD} B, trim {TRIM_THRESHOLD} B"
        );
    } else {
        tracing::warn!(mmap_ok, trim_ok, "mallopt failed to pin malloc thresholds");
    }
    mmap_ok && trim_ok
}

/// Other platforms do not use glibc malloc: nothing to pin.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(super) fn pin_malloc_thresholds() -> bool {
    false
}

pub(super) fn env_core(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
}

#[cfg(target_os = "linux")]
pub(super) fn pin_current_thread_to_core(name: &str, label: &str) {
    let Some(core) = env_core(name) else {
        return;
    };
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(core, &mut set);
        let rc = libc::pthread_setaffinity_np(
            libc::pthread_self(),
            std::mem::size_of::<libc::cpu_set_t>(),
            &set,
        );
        if rc == 0 {
            tracing::info!("{label} pinned to cpu {core} via {name}");
        } else {
            tracing::warn!(
                "{label} failed to pin to cpu {core} via {name}: {}",
                std::io::Error::from_raw_os_error(rc)
            );
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn pin_current_thread_to_core(name: &str, label: &str) {
    if let Some(core) = env_core(name) {
        tracing::warn!(
            "{label} requested cpu pin {core} via {name}, but this platform does not support pthread affinity"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An operator's GLIBC_TUNABLES that sets either threshold wins; other
    /// tunables do not stop the OMS from pinning them.
    #[test]
    fn operator_tunables_that_set_a_threshold_are_respected() {
        assert!(!tunables_set_malloc_thresholds(None));
        assert!(!tunables_set_malloc_thresholds(Some(
            "glibc.malloc.arena_max=2"
        )));
        assert!(tunables_set_malloc_thresholds(Some(
            "glibc.malloc.mmap_threshold=33554432"
        )));
        assert!(tunables_set_malloc_thresholds(Some(
            "glibc.malloc.arena_max=2:glibc.malloc.trim_threshold=67108864"
        )));
    }

    /// On glibc the call is made and takes effect: a 1 MiB block, mmapped
    /// under the 128 KiB default threshold, now comes from the arena.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn pinning_keeps_mid_sized_blocks_off_mmap() {
        if std::env::var("GLIBC_TUNABLES").is_ok() {
            return;
        }
        assert!(
            pin_malloc_thresholds(),
            "mallopt must be called and succeed"
        );
        // SAFETY: plain allocator calls; the block is freed before return.
        unsafe {
            let before = libc::mallinfo2().hblks;
            let block = libc::malloc(1 << 20);
            assert!(!block.is_null());
            let during = libc::mallinfo2().hblks;
            libc::free(block);
            assert_eq!(during, before, "a 1 MiB block must not get its own mmap");
        }
    }
}
