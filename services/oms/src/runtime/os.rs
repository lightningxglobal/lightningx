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
