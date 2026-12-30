//! Windows output selection. Keep these decisions independent of the Win32 calls so
//! the same tests cover the interactive host and the pre-login worker.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsSource {
    Kuku,
    Default,
    External,
}

pub(crate) fn settings_source(directory: Option<&std::path::Path>) -> SettingsSource {
    match directory {
        None => SettingsSource::Default,
        Some(dir)
            if dir.to_str().is_some_and(|raw| {
                raw.trim_end_matches(['/', '\\'])
                    .replace('/', "\\")
                    .eq_ignore_ascii_case(super::KUKU_VDD_ROOT_DIR)
            }) =>
        {
            SettingsSource::Kuku
        }
        Some(_) => SettingsSource::External,
    }
}

pub(crate) fn is_basic_display(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    [
        "basic display",
        "basic render",
        "基本显示适配器",
        "基本顯示卡",
        "基本渲染驱动程序",
    ]
    .iter()
    .any(|name| lower.contains(name))
}

/// Recognize only a QEMU console using the basic driver. A physical GPU with a
/// missing vendor driver, or another app's virtual monitor, must remain selectable.
pub(crate) fn is_qemu_console(description: &str, hardware_id: &str) -> bool {
    is_basic_display(description) && is_qemu_adapter(hardware_id)
}

/// Both GDI hardware IDs and CCD adapter interface paths refer to the same
/// device. The latter contain '#' separators and a Win32 device namespace.
pub(crate) fn is_qemu_adapter(hardware_id: &str) -> bool {
    let id = hardware_id.to_ascii_lowercase().replace('#', r"\");
    let id = id.strip_prefix(r"\\?\").unwrap_or(&id);
    // QEMU standard VGA, QXL and virtio-gpu, respectively.
    [
        r"pci\ven_1234&dev_1111",
        r"pci\ven_1b36&dev_0100",
        r"pci\ven_1af4&dev_1050",
    ]
    .iter()
    .any(|prefix| {
        id.strip_prefix(prefix)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with(['&', '\\']))
    })
}

/// Only promote the managed display for a known pair. Both outputs stay selectable.
pub(crate) fn prefer_managed_screen(
    auto: bool,
    rdp: bool,
    live_count: usize,
    qemu_console: bool,
    managed_mtt: bool,
) -> bool {
    auto && !rdp && live_count == 2 && qemu_console && managed_mtt
}

pub(crate) fn is_rdp_adapter(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    [
        "microsoft remote display",
        "rdpudd",
        "rdpdd",
        "rdpidd",
        "远程显示适配器",
        "遠端顯示卡",
    ]
    .iter()
    .any(|name| lower.contains(name))
}

/// GDI can localize DeviceString. Use the hardware ID as well, just as the
/// provisioning probe does. Basic and RDP devices cannot be claimed as IDDs.
pub(crate) fn is_virtual_output(description: &str, hardware_id: &str) -> bool {
    !is_basic_display(description)
        && !is_rdp_adapter(description)
        && !is_rdp_adapter(hardware_id)
        && (super::is_indirect_or_virtual_adapter_name_str(description)
            || super::is_mtt_vdd_adapter_name(description, hardware_id))
}

/// Offer common 16:9 and 16:10 sizes, including a lower-bandwidth 720p
/// option, only when the live adapter actually advertises them.
pub(crate) fn local_resolutions(
    current: (u32, u32),
    modes: &[(u32, u32, u32, u32)],
) -> Vec<(u32, u32)> {
    let mut sizes = vec![current];
    for &(w, h, _, orientation) in modes {
        if orientation == 0
            && matches!(
                (w, h),
                (1280, 720)
                    | (1280, 800)
                    | (1600, 900)
                    | (1920, 1080)
                    | (1920, 1200)
                    | (2560, 1440)
                    | (2560, 1600)
                    | (3840, 2160)
            )
        {
            sizes.push((w, h));
        }
    }
    sizes.sort_unstable();
    sizes.dedup();
    sizes
}

/// ChangeDisplaySettingsEx requires the new rectangle to touch an existing
/// display. Use the y coordinate of the actual rightmost monitor, even when it
/// lies above or below the primary. An empty desktop starts at the origin.
pub(crate) fn adjacent_position(
    monitors: impl IntoIterator<Item = (i32, i32, u32, u32)>,
) -> (i32, i32) {
    monitors
        .into_iter()
        .filter(|&(_, _, w, h)| w != 0 && h != 0)
        .filter_map(|(x, y, w, _)| Some((x.checked_add(i32::try_from(w).ok()?)?, y)))
        .max_by_key(|&(right, y)| (right, std::cmp::Reverse(y.unsigned_abs())))
        .unwrap_or((0, 0))
}

/// Some WDDM drivers only enumerate with flags=0. Use the same test during
/// driver probing and when selecting the list for ChangeDisplaySettingsEx.
pub(crate) fn mode_flags(mut has_first_mode: impl FnMut(u32) -> bool) -> Option<u32> {
    const EDS_ROTATEDMODE: u32 = 4;
    [EDS_ROTATEDMODE, 0]
        .into_iter()
        .find(|&flags| has_first_mode(flags))
}

use super::{VddDriverVariant, WindowsDriverArch};

/// Match the installed PnP version from the signed INF, not the release
/// label saved at installation. Windows Update can rebind a driver.
pub(crate) fn bound_variant(arch: WindowsDriverArch, version: &str) -> Option<VddDriverVariant> {
    match (arch, version.trim()) {
        (WindowsDriverArch::X64, "26.12.3.103") | (WindowsDriverArch::Arm64, "26.12.3.105") => {
            Some(VddDriverVariant::Win11IddCx111)
        }
        (WindowsDriverArch::X64, "11.30.4.434") | (WindowsDriverArch::Arm64, "11.34.52.718") => {
            Some(VddDriverVariant::Win10Legacy2412)
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DriverSwitchState {
    pub build: u32,
    pub managed: bool,
    pub console: bool,
    pub pipe: bool,
    pub attached: bool,
    pub usable: u32,
    pub installed: Option<VddDriverVariant>,
}

impl DriverSwitchState {
    /// Only a local, explicit action can select the other packaged driver.
    /// Never touch an active display, an unknown version or somebody else's IDD.
    pub(crate) fn offered_target(self) -> Option<VddDriverVariant> {
        if !self.managed || !self.console || self.build < 22_000 || self.attached {
            return None;
        }
        match self.installed? {
            VddDriverVariant::Win11IddCx111 if self.pipe && self.usable == 0 => {
                Some(VddDriverVariant::Win10Legacy2412)
            }
            VddDriverVariant::Win10Legacy2412 => Some(VddDriverVariant::Win11IddCx111),
            _ => None,
        }
    }
}

pub(crate) fn switch_helper_result(exit: u32) -> Result<(), String> {
    match exit {
        0 => Ok(()),
        3010 => Err("VIRTUAL_DISPLAY_REBOOT_REQUIRED: driver switch pending".into()),
        _ => Err(format!("VIRTUAL_DISPLAY_SWITCH_FAILED: helper exit={exit}")),
    }
}

/// Failure of an *activation* request, after setup has run. Reserve
/// IDD_MISSING for a machine on which provisioning has not happened.
pub(crate) fn activation_error(
    pipe: bool,
    adapters: u32,
    usable: u32,
    problem: Option<u32>,
    ccd_error: Option<i32>,
) -> String {
    let code = match (problem, ccd_error, usable, adapters, pipe) {
        (Some(_), ..) => "VIRTUAL_DISPLAY_DEVICE_PROBLEM",
        (_, Some(5), ..) => "VIRTUAL_DISPLAY_CONSOLE_REQUIRED",
        (_, _, 0, 0, false) => "VIRTUAL_DISPLAY_PIPE_TIMEOUT",
        (_, _, 0, 0, true) => "VIRTUAL_DISPLAY_NO_OUTPUT",
        (_, _, 0, _, _) => "VIRTUAL_DISPLAY_NO_MODES",
        _ => "VIRTUAL_DISPLAY_ATTACH_FAILED",
    };
    format!(
        "{code}: pipe_reachable={pipe} mtt_adapter_count={adapters} usable_mtt_adapters={usable} pnp_problem={} ccd_error={}",
        problem.unwrap_or_default(),
        ccd_error.unwrap_or_default()
    )
}

// Native DISPLAYCONFIG_PATH_INFO layout used without QDC_VIRTUAL_MODE_AWARE.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WinCcdPathSourceInfo {
    pub(crate) adapter_low: u32,
    pub(crate) adapter_high: i32,
    pub(crate) id: u32,
    pub(crate) mode_info_idx: u32,
    pub(crate) status_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WinCcdPathTargetInfo {
    pub(crate) adapter_low: u32,
    pub(crate) adapter_high: i32,
    pub(crate) id: u32,
    pub(crate) mode_info_idx: u32,
    pub(crate) output_technology: u32,
    pub(crate) rotation: u32,
    pub(crate) scaling: u32,
    pub(crate) refresh_num: u32,
    pub(crate) refresh_den: u32,
    pub(crate) scan_line_ordering: u32,
    pub(crate) target_available: i32,
    pub(crate) status_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WinCcdPathInfo {
    pub(crate) source_info: WinCcdPathSourceInfo,
    pub(crate) target_info: WinCcdPathTargetInfo,
    pub(crate) flags: u32,
}

impl WinCcdPathInfo {
    pub(crate) fn active(&self) -> bool {
        self.flags & 1 != 0
    }

    pub(crate) fn adapter(&self) -> (u32, i32) {
        (self.target_info.adapter_low, self.target_info.adapter_high)
    }

    fn source(&self) -> (u32, i32, u32) {
        let s = self.source_info;
        (s.adapter_low, s.adapter_high, s.id)
    }

    fn target(&self) -> (u32, i32, u32) {
        let t = self.target_info;
        (t.adapter_low, t.adapter_high, t.id)
    }
}

/// Native DISPLAYCONFIG_MODE_INFO, without QDC_VIRTUAL_MODE_AWARE. The union
/// is 48 bytes and 8-byte aligned. Only interpret its first 20 bytes for a
/// DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE. Other records round-trip unchanged.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WinCcdModeInfo {
    info_type: u32,
    id: u32,
    adapter_low: u32,
    adapter_high: i32,
    width: u32,
    height: u32,
    pixel_format: u32,
    x: i32,
    y: i32,
    rest: [u32; 7],
}

/// Move both active sources together so that only MttVDD is at the origin.
/// Never switch off the console, change a mode or persist this in the database.
/// Reject duplicate sources, stale device names, and clones before any mutation.
pub(crate) fn plan_primary_pair(
    paths: &[WinCcdPathInfo],
    modes: &mut [WinCcdModeInfo],
    primary_name: &str,
    console_name: &str,
    mut name: impl FnMut(&WinCcdPathInfo) -> Option<String>,
) -> Option<[WinCcdPathInfo; 2]> {
    let [one, two] = paths else { return None };
    if !one.active()
        || !two.active()
        || one.source() == two.source()
        || one.target() == two.target()
    {
        return None;
    }
    let (v, c) = if name(one)?.eq_ignore_ascii_case(primary_name) {
        if !name(two)?.eq_ignore_ascii_case(console_name) {
            return None;
        }
        (one, two)
    } else {
        if !name(one)?.eq_ignore_ascii_case(console_name)
            || !name(two)?.eq_ignore_ascii_case(primary_name)
        {
            return None;
        }
        (two, one)
    };
    let source = |p: &WinCcdPathInfo| {
        let i = p.source_info.mode_info_idx as usize;
        let m = modes.get(i)?;
        (m.info_type == 1
            && (m.adapter_low, m.adapter_high, m.id) == p.source()
            && m.width > 0
            && m.height > 0)
            .then_some((i, m.x, m.y))
    };
    let (vi, vx, vy) = source(v)?;
    let (ci, cx, cy) = source(c)?;
    if (cx, cy) != (0, 0) || (vx, vy) == (0, 0) {
        return None;
    }
    let next_x = cx.checked_sub(vx)?;
    let next_y = cy.checked_sub(vy)?;
    modes[vi].x = 0;
    modes[vi].y = 0;
    modes[ci].x = next_x;
    modes[ci].y = next_y;
    Some([*v, *c])
}

/// QDC_ALL_PATHS includes impossible combinations, inactive sources of active
/// targets, and other vendors' IDDs. Only extend onto a confirmed MttVDD target
/// using an unused source. The source + target modes of all live paths stay intact.
pub(crate) fn plan_mtt_extension(
    paths: &[WinCcdPathInfo],
    desired: u32,
    mut is_mtt: impl FnMut((u32, i32)) -> bool,
) -> Option<Vec<WinCcdPathInfo>> {
    let mut active: Vec<_> = paths
        .iter()
        .copied()
        .filter(WinCcdPathInfo::active)
        .collect();
    if desired == 0 || active.iter().filter(|p| is_mtt(p.adapter())).count() >= desired as usize {
        return None;
    }
    let mut extra = *paths.iter().find(|p| {
        !p.active()
            && p.target_info.target_available != 0
            && p.adapter() == (p.source_info.adapter_low, p.source_info.adapter_high)
            && is_mtt(p.adapter())
            && !active
                .iter()
                .any(|a| a.source() == p.source() || a.target() == p.target())
    })?;
    extra.flags = 1; // DISPLAYCONFIG_PATH_ACTIVE
    // Ask Windows to pick modes only for the new path. The requested resolution
    // is applied through the normal GDI flow after this target is visible.
    extra.source_info.mode_info_idx = u32::MAX;
    extra.target_info.mode_info_idx = u32::MAX;
    extra.target_info.refresh_num = 0;
    extra.target_info.refresh_den = 0;
    extra.target_info.scan_line_ordering = 0;
    extra.target_info.rotation = 1; // DISPLAYCONFIG_ROTATION_IDENTITY
    extra.target_info.scaling = 128; // DISPLAYCONFIG_SCALING_PREFERRED
    active.push(extra);
    Some(active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_source_uses_the_registered_directory_without_assuming_ownership() {
        use std::path::Path;
        assert_eq!(settings_source(None), SettingsSource::Default);
        for path in [
            super::super::KUKU_VDD_ROOT_DIR,
            "c:/programdata/KuKuRemote/VDD/",
            r"C:\ProgramData\KuKuRemote\vdd\",
        ] {
            assert_eq!(settings_source(Some(Path::new(path))), SettingsSource::Kuku);
        }
        for path in [
            r"C:\VirtualDisplayDriver",
            r"C:\ProgramData\KuKuRemote\vdd-other",
            r"C:\ProgramData\KuKuRemote\vdd\..\vdd2",
        ] {
            assert_eq!(
                settings_source(Some(Path::new(path))),
                SettingsSource::External
            );
        }
    }

    #[test]
    fn driver_switch_reboot_survives_elevation() {
        assert!(switch_helper_result(0).is_ok());
        assert!(
            switch_helper_result(3010)
                .unwrap_err()
                .starts_with("VIRTUAL_DISPLAY_REBOOT_REQUIRED")
        );
        assert!(
            switch_helper_result(1)
                .unwrap_err()
                .starts_with("VIRTUAL_DISPLAY_SWITCH_FAILED")
        );
    }

    #[test]
    fn fnos_22631_only_offers_explicit_compatibility_when_no_modes_are_available() {
        use VddDriverVariant::*;
        let observed = DriverSwitchState {
            build: 22631,
            managed: true,
            console: true,
            pipe: true,
            attached: false,
            usable: 0,
            installed: bound_variant(WindowsDriverArch::X64, "26.12.3.103"),
        };
        assert_eq!(observed.offered_target(), Some(Win10Legacy2412));
        for state in [
            DriverSwitchState {
                build: 19045,
                ..observed
            },
            DriverSwitchState {
                managed: false,
                ..observed
            },
            DriverSwitchState {
                console: false,
                ..observed
            },
            DriverSwitchState {
                pipe: false,
                ..observed
            },
            DriverSwitchState {
                attached: true,
                ..observed
            },
            DriverSwitchState {
                usable: 1,
                ..observed
            },
            DriverSwitchState {
                installed: None,
                ..observed
            },
        ] {
            assert_eq!(state.offered_target(), None);
        }
        let legacy = DriverSwitchState {
            installed: bound_variant(WindowsDriverArch::X64, "11.30.4.434"),
            pipe: false,
            ..observed
        };
        assert_eq!(legacy.offered_target(), Some(Win11IddCx111));
        assert_eq!(
            DriverSwitchState {
                attached: true,
                ..legacy
            }
            .offered_target(),
            None
        );
        assert_eq!(bound_variant(WindowsDriverArch::Arm64, "26.12.3.103"), None);
        assert_eq!(
            bound_variant(WindowsDriverArch::Arm64, "11.34.52.718"),
            Some(Win10Legacy2412)
        );
        assert_eq!(
            bound_variant(WindowsDriverArch::Arm64, "26.12.3.105"),
            Some(Win11IddCx111)
        );
        assert_eq!(bound_variant(WindowsDriverArch::X64, "26.12.4.101"), None);
    }

    #[test]
    fn activation_diagnostics_distinguish_missing_modes_from_a_missing_driver() {
        let cases = [
            ((true, 0, 0, None, None), "VIRTUAL_DISPLAY_NO_OUTPUT"),
            ((true, 1, 0, None, None), "VIRTUAL_DISPLAY_NO_MODES"),
            (
                (true, 1, 1, None, Some(1610)),
                "VIRTUAL_DISPLAY_ATTACH_FAILED",
            ),
            ((false, 0, 0, None, None), "VIRTUAL_DISPLAY_PIPE_TIMEOUT"),
            (
                (true, 0, 0, None, Some(5)),
                "VIRTUAL_DISPLAY_CONSOLE_REQUIRED",
            ),
            (
                (false, 0, 0, Some(31), None),
                "VIRTUAL_DISPLAY_DEVICE_PROBLEM",
            ),
        ];
        for ((pipe, all, usable, problem, rc), expected) in cases {
            let err = activation_error(pipe, all, usable, problem, rc);
            assert_eq!(err.split_once(':').unwrap().0, expected);
            if let Some(problem) = problem {
                assert!(err.contains(&format!("pnp_problem={problem}")));
            }
        }
    }

    #[test]
    fn ccd_native_layout() {
        assert_eq!(size_of::<WinCcdPathSourceInfo>(), 20);
        assert_eq!(size_of::<WinCcdPathTargetInfo>(), 48);
        assert_eq!(size_of::<WinCcdPathInfo>(), 72);
        assert_eq!(size_of::<WinCcdModeInfo>(), 64);
        assert_eq!(align_of::<WinCcdModeInfo>(), 8);
        assert_eq!(std::mem::offset_of!(WinCcdModeInfo, x), 28);
        assert_eq!(std::mem::offset_of!(WinCcdModeInfo, y), 32);
    }

    fn path(adapter: u32, src: u32, dst: u32, active: bool) -> WinCcdPathInfo {
        WinCcdPathInfo {
            source_info: WinCcdPathSourceInfo {
                adapter_low: adapter,
                id: src,
                mode_info_idx: 2,
                ..Default::default()
            },
            target_info: WinCcdPathTargetInfo {
                adapter_low: adapter,
                id: dst,
                mode_info_idx: 3,
                target_available: 1,
                refresh_num: 60,
                refresh_den: 1,
                ..Default::default()
            },
            flags: u32::from(active),
        }
    }

    #[test]
    fn qemu_console_needs_known_pci_id_managed_mtt_and_enabled_auto_takeover() {
        let desc = "Microsoft 基本显示适配器";
        assert!(is_qemu_adapter(
            r"\\?\PCI#VEN_1234&DEV_1111&SUBSYS_11001AF4#1#{guid}"
        ));
        assert!(!is_qemu_adapter(r"\\?\PCI#VEN_8086&DEV_1111#1#{guid}"));
        for id in [
            r"PCI\VEN_1234&DEV_1111&SUBSYS_11001AF4",
            r"pci\ven_1b36&dev_0100",
            r"PCI\VEN_1AF4&DEV_1050\1",
        ] {
            assert!(is_qemu_console(desc, id));
            assert!(!is_qemu_console("GameViewer Virtual Display Adapter", id));
        }
        for id in [
            "",
            r"PCI\VEN_8086&DEV_1111",
            r"PCI\VEN_1234&DEV_11110",
            r"ROOT\DISPLAY",
        ] {
            assert!(!is_qemu_console(desc, id));
        }
        assert!(prefer_managed_screen(true, false, 2, true, true));
        for (auto, rdp, count, vm, own) in [
            (false, false, 2, true, true),
            (true, true, 2, true, true),
            (true, false, 1, true, true),
            (true, false, 3, true, true),
            (true, false, 2, false, true),
            (true, false, 2, true, false),
        ] {
            assert!(!prefer_managed_screen(auto, rdp, count, vm, own));
        }
    }

    #[test]
    fn local_controls_include_current_size_and_only_live_supported_landscape_modes() {
        let modes = [
            (1920, 1080, 60, 0),
            (1920, 1080, 120, 0),
            (2560, 1600, 60, 0),
            (1280, 720, 60, 0),
            (3840, 2160, 60, 1),
            (800, 600, 60, 0),
        ];
        assert_eq!(
            local_resolutions((1680, 1050), &modes),
            [(1280, 720), (1680, 1050), (1920, 1080), (2560, 1600)]
        );
        assert_eq!(local_resolutions((1920, 1080), &[]), [(1920, 1080)]);
    }

    fn pair() -> ([WinCcdPathInfo; 2], [WinCcdModeInfo; 4]) {
        let mut console = path(1, 0, 0, true);
        console.source_info.mode_info_idx = 0;
        console.target_info.mode_info_idx = 1;
        let vdd = path(2, 0, 0, true);
        let base = WinCcdModeInfo {
            info_type: 1,
            adapter_low: 1,
            width: 1280,
            height: 800,
            ..Default::default()
        };
        let idd = WinCcdModeInfo {
            adapter_low: 2,
            width: 1920,
            height: 1080,
            x: 1280,
            ..base
        };
        let target = WinCcdModeInfo {
            info_type: 2,
            rest: [11; 7],
            ..Default::default()
        };
        ([console, vdd], [base, target, idd, target])
    }

    fn device_for_path(p: &WinCcdPathInfo) -> Option<String> {
        Some(format!("display{}", p.source_info.adapter_low))
    }

    #[test]
    fn qemu_primary_translation_preserves_console_geometry_modes_and_target_records() {
        for (x, y) in [(1280, 0), (-1920, -100), (0, 800), (50, -1080)] {
            let (mut paths, mut modes) = pair();
            modes[2].x = x;
            modes[2].y = y;
            let mut expected = modes;
            expected[0].x = -x;
            expected[0].y = -y;
            expected[2].x = 0;
            expected[2].y = 0;
            if x < 0 {
                paths.swap(0, 1);
            }
            let plan =
                plan_primary_pair(&paths, &mut modes, "DISPLAY2", "display1", device_for_path)
                    .unwrap();
            assert_eq!(plan[0].source_info.adapter_low, 2);
            assert_eq!(plan[1].source_info.adapter_low, 1);
            assert_eq!(modes, expected);
            assert!(
                plan_primary_pair(&plan, &mut modes, "display2", "display1", device_for_path)
                    .is_none()
            );
        }
    }

    #[test]
    fn qemu_primary_refuses_clone_disconnection_and_topology_races_without_changes() {
        for i in 0..10 {
            let (mut paths, mut modes) = pair();
            match i {
                0 => paths[0].flags = 0,
                1 => paths[0].source_info = paths[1].source_info,
                2 => paths[0].target_info = paths[1].target_info,
                3 => modes[0].adapter_low = 99,
                4 => modes[2].info_type = 2,
                5 => modes[2].x = 0,
                6 => modes[2].height = 0,
                7 => paths[0].source_info.mode_info_idx = u32::MAX,
                8 => modes[2].x = i32::MIN,
                _ => modes[0].x = 123,
            }
            let snapshot = modes;
            assert!(
                plan_primary_pair(&paths, &mut modes, "display2", "display1", device_for_path)
                    .is_none()
            );
            assert_eq!(modes, snapshot);
        }
        let (paths, mut modes) = pair();
        assert!(
            plan_primary_pair(
                &paths[..1],
                &mut modes,
                "display2",
                "display1",
                device_for_path
            )
            .is_none()
        );
        assert!(
            plan_primary_pair(&paths, &mut modes, "display3", "display1", device_for_path)
                .is_none()
        );
    }

    #[test]
    fn inactive_mtt_extends_the_console_without_touching_other_adapters() {
        let console = path(1, 0, 0, true);
        let gameviewer = path(2, 0, 0, false);
        let mtt = path(3, 0, 0, false);
        let mut offline = path(3, 1, 1, false);
        offline.target_info.target_available = 0;
        let paths = [gameviewer, offline, console, mtt];
        let is_mtt = |adapter| adapter == (3, 0);
        let result = plan_mtt_extension(&paths, 1, is_mtt).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], console);
        assert_eq!(result[1].target(), (3, 0, 0));
        assert!(result[1].active());
        assert_eq!(result[1].target_info.mode_info_idx, u32::MAX);
        assert_eq!(result[1].source_info.mode_info_idx, u32::MAX);
        assert!(plan_mtt_extension(&paths, 1, |_| false).is_none());
        assert!(plan_mtt_extension(&paths[..3], 1, is_mtt).is_none());
        assert!(plan_mtt_extension(&paths, 0, is_mtt).is_none());
        assert_eq!(plan_mtt_extension(&[mtt], 1, is_mtt).unwrap().len(), 1);
    }

    #[test]
    fn never_clone_or_reuse_an_active_source_or_target() {
        let paths = [
            path(3, 0, 0, true),
            path(3, 0, 1, false),
            path(3, 1, 0, false),
            path(3, 1, 1, false),
        ];
        assert!(plan_mtt_extension(&paths, 1, |_| true).is_none());
        assert!(plan_mtt_extension(&paths[..3], 2, |_| true).is_none());
        let result = plan_mtt_extension(&paths, 2, |_| true).unwrap();
        assert_eq!(result[1].source(), (3, 0, 1));
        assert_eq!(result[1].target(), (3, 0, 1));
    }

    #[test]
    fn adjacent_to_small_desktop_and_offset_monitors() {
        assert_eq!(adjacent_position([]), (0, 0));
        assert_eq!(adjacent_position([(0, 0, 1280, 800)]), (1280, 0));
        assert_eq!(
            adjacent_position([(0, 0, 1280, 800), (1280, -1300, 1920, 1440)]),
            (3200, -1300)
        );
        assert_eq!(
            adjacent_position([(-1920, 0, 1920, 1080), (0, 0, 0, 0)]),
            (0, 0)
        );
        assert_eq!(
            adjacent_position([(0, 0, 1920, 1080), (0, 1080, 1920, 1080)]),
            (1920, 0)
        );
    }

    #[test]
    fn mode_probe_uses_plain_enumeration_when_rotation_is_unavailable() {
        assert_eq!(mode_flags(|_| true), Some(4));
        assert_eq!(mode_flags(|f| f == 0), Some(0));
        assert_eq!(mode_flags(|_| false), None);
    }

    #[test]
    fn localized_devices_keep_their_real_role() {
        assert!(is_basic_display("Microsoft 基本显示适配器"));
        assert!(is_basic_display("Microsoft Basic Display Adapter"));
        assert!(!is_virtual_output(
            "Microsoft 基本显示适配器",
            r"PCI\VEN_1234"
        ));
        assert!(!is_virtual_output("Microsoft Basic Display Adapter", ""));
        assert!(!is_virtual_output("Virtual Display", r"ROOT\RDPIDD"));
        assert!(is_virtual_output("虚拟显示驱动", r"ROOT\MttVDD"));
        assert!(is_virtual_output(
            "Virtual Display Driver",
            r"ROOT\DISPLAY\0001"
        ));
        assert!(!is_virtual_output(
            "Intel(R) Iris(R) Xe Graphics",
            r"PCI\VEN_8086"
        ));
    }
}
