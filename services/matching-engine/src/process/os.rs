pub(crate) fn env_core_at(name: &str, index: usize) -> Option<usize> {
    let value = std::env::var(name).ok()?;
    let mut cores = value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<usize>().ok());
    cores.nth(index)
}

#[cfg(target_os = "linux")]
pub(crate) fn pin_current_thread_to_core(name: &str, index: usize, label: &str) {
    let Some(core) = env_core_at(name, index) else {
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
            tracing::info!("{label} pinned to cpu {core} via {name}[{index}]");
        } else {
            tracing::warn!(
                "{label} failed to pin to cpu {core} via {name}[{index}]: {}",
                std::io::Error::from_raw_os_error(rc)
            );
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn pin_current_thread_to_core(name: &str, index: usize, label: &str) {
    if let Some(core) = env_core_at(name, index) {
        tracing::warn!(
            "{label} requested cpu pin {core} via {name}[{index}], but this platform does not support pthread affinity"
        );
    }
}

/// Leave the sequencer or symbol thread's inherited pin before background I/O.
pub(crate) fn restore_process_affinity() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    unsafe {
        let mut mask: libc::cpu_set_t = std::mem::zeroed();
        let size = std::mem::size_of_val(&mask);
        if libc::sched_getaffinity(libc::getpid(), size, &mut mask) != 0
            || libc::sched_setaffinity(0, size, &mask) != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}
