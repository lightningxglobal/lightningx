pub(super) fn env_core_at(name: &str, index: usize) -> Option<usize> {
    let value = std::env::var(name).ok()?;
    let mut cores = value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<usize>().ok());
    cores.nth(index)
}

#[cfg(target_os = "linux")]
pub(super) fn pin_current_thread_to_core(name: &str, index: usize, label: &str) {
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
pub(super) fn pin_current_thread_to_core(name: &str, index: usize, label: &str) {
    if let Some(core) = env_core_at(name, index) {
        tracing::warn!(
            "{label} requested cpu pin {core} via {name}[{index}], but this platform does not support pthread affinity"
        );
    }
}
