//! Which graphics APIs the GUI asks wgpu for, in order. Limiting wgpu to the
//! one API that will be used keeps it from loading the others' drivers.

/// A graphics API choice, independent of wgpu's types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gpu {
    Dx12,
    Vulkan,
    /// Whatever wgpu supports on this system (its default).
    All,
}

/// APIs to try in order: `choice` is the `HDIR_GUI_BACKEND` value
/// (`dx12`, `vulkan`, `all`; anything else is ignored). On Windows the default
/// is DX12 first, then everything; elsewhere everything.
pub fn candidates(windows: bool, choice: Option<&str>) -> Vec<Gpu> {
    let first = match choice.map(|c| c.trim().to_ascii_lowercase()).as_deref() {
        Some("dx12") => Gpu::Dx12,
        Some("vulkan") => Gpu::Vulkan,
        Some("all") => Gpu::All,
        _ if windows => Gpu::Dx12,
        _ => Gpu::All,
    };
    if first == Gpu::All {
        vec![Gpu::All]
    } else {
        vec![first, Gpu::All]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_tries_dx12_then_everything() {
        assert_eq!(candidates(true, None), vec![Gpu::Dx12, Gpu::All]);
    }

    #[test]
    fn other_systems_use_the_default() {
        assert_eq!(candidates(false, None), vec![Gpu::All]);
    }

    #[test]
    fn the_env_value_picks_one_and_falls_back_to_all() {
        assert_eq!(
            candidates(true, Some("vulkan")),
            vec![Gpu::Vulkan, Gpu::All]
        );
        assert_eq!(candidates(true, Some("DX12")), vec![Gpu::Dx12, Gpu::All]);
        assert_eq!(candidates(true, Some(" all ")), vec![Gpu::All]);
        assert_eq!(
            candidates(false, Some("vulkan")),
            vec![Gpu::Vulkan, Gpu::All]
        );
        assert_eq!(candidates(true, Some("")), vec![Gpu::Dx12, Gpu::All]);
        assert_eq!(candidates(true, Some("metal?")), vec![Gpu::Dx12, Gpu::All]);
    }
}
