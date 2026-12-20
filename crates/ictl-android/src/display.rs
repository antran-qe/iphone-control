//! The screen of a device in dp: size, density and rotation.
//!
//! Everything that leaves this crate is in dp (`dp = px / (density / 160)`), in the orientation
//! the screen has right now. `wm size` is not that orientation: it keeps printing the size of
//! the panel held upright, also when the phone lies on its side. So the rotation is read from
//! `dumpsys display` and the two sides are swapped here.

use ictl_types::{DisplayGeometry, ScreenSize};

/// The density at which one px is one dp.
const BASE_DENSITY: f64 = 160.0;
/// The line of `dumpsys display` with the display info the window manager set on a logical
/// display: its `rotation N` is the rotation the UI is drawn in.
const OVERRIDE_INFO_KEY: &str = "mOverrideDisplayInfo=DisplayInfo{";
/// The field of a `DisplayInfo{…}` that names the built-in display. Android 11 prints the name
/// and the id in one quoted field (`"Built-in Screen, displayId 0"`), so there the field ends with
/// the closing quote.
const BUILT_IN_DISPLAY: [&str; 2] = ["displayId 0", "displayId 0\""];

/// The size, density and rotation of one display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    /// Width and height in px, in the current orientation.
    px: (u32, u32),
    density: u32,
    /// 0, 90, 180 or 270.
    rotation: u16,
}

impl Display {
    /// Builds a display from the output of `wm size` and `wm density`, and the rotation.
    ///
    /// An `Override` line wins over the `Physical` one. `wm size` is the upright size: for a
    /// rotation of 90 or 270 the two sides are swapped.
    pub fn parse(wm_size: &str, wm_density: &str, rotation: u16) -> Result<Display, String> {
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(format!("rotation {rotation} is not 0, 90, 180 or 270"));
        }
        let size = wm_value(wm_size, "size").ok_or_else(|| format!("no size in `wm size`: {:?}", wm_size.trim()))?;
        let (w, h) = size.split_once('x').ok_or_else(|| format!("size {size:?} is not <w>x<h>"))?;
        let upright: (u32, u32) = match (w.trim().parse(), h.trim().parse()) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => (w, h),
            _ => return Err(format!("size {size:?} is not <w>x<h> in px")),
        };
        let density = wm_value(wm_density, "density")
            .ok_or_else(|| format!("no density in `wm density`: {:?}", wm_density.trim()))?;
        let density: u32 = match density.parse() {
            Ok(d) if d > 0 => d,
            _ => return Err(format!("density {density:?} is not a positive number")),
        };
        let px = if rotation % 180 == 90 { (upright.1, upright.0) } else { upright };
        Ok(Display { px, density, rotation })
    }

    /// px per dp.
    pub fn scale(&self) -> f64 {
        f64::from(self.density) / BASE_DENSITY
    }

    /// Converts a point from px to dp.
    pub fn to_dp(&self, px: (f64, f64)) -> (f64, f64) {
        let scale = self.scale();
        (px.0 / scale, px.1 / scale)
    }

    /// Converts a point from dp to px.
    pub fn to_px(&self, dp: (f64, f64)) -> (f64, f64) {
        let scale = self.scale();
        (dp.0 * scale, dp.1 * scale)
    }

    /// Width and height in px, in the current orientation.
    pub fn size_px(&self) -> (u32, u32) {
        self.px
    }

    /// The screen size in dp.
    pub fn screen(&self) -> ScreenSize {
        let (width, height) = self.to_dp((f64::from(self.px.0), f64::from(self.px.1)));
        ScreenSize { width, height }
    }

    /// The geometry in dp. The id changes with the rotation and with the density, so a queued
    /// coordinate measured before either change is known to be stale.
    pub fn geometry(&self) -> DisplayGeometry {
        let ScreenSize { width, height } = self.screen();
        DisplayGeometry {
            id: format!("{}x{}@{}r{}", self.px.0, self.px.1, self.density, self.rotation),
            width,
            height,
            rotation: self.rotation,
        }
    }
}

/// The value of the `Override <key>:` line of `wm size` or `wm density`, else of `Physical <key>:`.
fn wm_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let find = |kind: &str| {
        let prefix = format!("{kind} {key}:");
        text.lines().find_map(|line| line.trim().strip_prefix(prefix.as_str())).map(str::trim)
    };
    find("Override").or_else(|| find("Physical"))
}

/// The rotation of the screen in degrees, from `dumpsys display`; `None` when it is not there.
///
/// It is the `rotation N` of the `mOverrideDisplayInfo` of the built-in display (display 0): the
/// logical rotation the UI is drawn in, a `Surface.ROTATION_*` value of 0, 1, 2 or 3 quarter
/// turns. Both formats are read: Android 11's `DisplayInfo{"Built-in Screen, displayId 0", …}`
/// and the later `DisplayInfo{"Built-in Screen", displayId 0, …}`. `None` also for
/// `mOverrideDisplayInfo=null`, which display 0 shows for a moment before the window manager sets
/// it. The `mCurrentOrientation=` of a display device is not used: it is the orientation of the
/// projection onto the panel, which differs from the UI rotation when the panel is mounted
/// turned, and the first one in the dump may belong to another display device.
pub fn parse_rotation(dumpsys_display: &str) -> Option<u16> {
    let info = dumpsys_display
        .lines()
        .filter_map(|line| line.trim().strip_prefix(OVERRIDE_INFO_KEY))
        .find(|info| info.split(", ").any(|field| BUILT_IN_DISPLAY.contains(&field)))?;
    let rest = info.split(", ").find_map(|field| field.strip_prefix("rotation "))?;
    match rest.parse::<u16>() {
        Ok(quarters @ 0..=3) => Some(quarters * 90),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMU_PORTRAIT_SIZE: &str = include_str!("../tests/fixtures/display/emulator-portrait-wm-size.txt");
    const EMU_PORTRAIT_DENSITY: &str = include_str!("../tests/fixtures/display/emulator-portrait-wm-density.txt");
    const EMU_PORTRAIT_DUMPSYS: &str = include_str!("../tests/fixtures/display/emulator-portrait-dumpsys-display.txt");
    const EMU_LANDSCAPE_SIZE: &str = include_str!("../tests/fixtures/display/emulator-landscape-wm-size.txt");
    const EMU_LANDSCAPE_DENSITY: &str = include_str!("../tests/fixtures/display/emulator-landscape-wm-density.txt");
    const EMU_LANDSCAPE_DUMPSYS: &str =
        include_str!("../tests/fixtures/display/emulator-landscape-dumpsys-display.txt");
    const EMU_OVERRIDE_SIZE: &str = include_str!("../tests/fixtures/display/emulator-override-wm-size.txt");
    const EMU_OVERRIDE_DENSITY: &str = include_str!("../tests/fixtures/display/emulator-override-wm-density.txt");

    const PIXEL_PORTRAIT_SIZE: &str = include_str!("../tests/fixtures/display/pixel-portrait-wm-size.txt");
    const PIXEL_PORTRAIT_DENSITY: &str = include_str!("../tests/fixtures/display/pixel-portrait-wm-density.txt");
    const PIXEL_PORTRAIT_DUMPSYS: &str = include_str!("../tests/fixtures/display/pixel-portrait-dumpsys-display.txt");
    const PIXEL_LANDSCAPE_SIZE: &str = include_str!("../tests/fixtures/display/pixel-landscape-wm-size.txt");
    const PIXEL_LANDSCAPE_DENSITY: &str = include_str!("../tests/fixtures/display/pixel-landscape-wm-density.txt");
    const PIXEL_LANDSCAPE_DUMPSYS: &str = include_str!("../tests/fixtures/display/pixel-landscape-dumpsys-display.txt");

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn pixel_portrait() {
        let rotation = parse_rotation(PIXEL_PORTRAIT_DUMPSYS).unwrap();
        let d = Display::parse(PIXEL_PORTRAIT_SIZE, PIXEL_PORTRAIT_DENSITY, rotation).unwrap();
        let screen = d.screen();
        assert!(close(screen.width, 1080.0 / (420.0 / 160.0)), "{screen:?}");
        assert!(close(screen.height, 2400.0 / (420.0 / 160.0)), "{screen:?}");
        assert!(close(screen.width, 411.43) && close(screen.height, 914.29), "{screen:?}");
    }

    #[test]
    fn override_density_wins() {
        let d =
            Display::parse("Physical size: 1080x2400\n", "Physical density: 420\nOverride density: 480\n", 0).unwrap();
        assert_eq!(d.scale(), 3.0);
        let d = Display::parse("Physical size: 1080x2400\n", "Physical density: 420\n", 0).unwrap();
        assert_eq!(d.scale(), 2.625);
    }

    #[test]
    fn override_size_wins_on_a_real_override() {
        let d = Display::parse(EMU_OVERRIDE_SIZE, EMU_OVERRIDE_DENSITY, 0).unwrap();
        assert_eq!(d.px, (1080, 2000));
        assert_eq!(d.density, 480);
        assert_eq!(d.screen(), ScreenSize { width: 360.0, height: 2000.0 / 3.0 });
    }

    #[test]
    fn landscape_swaps_dimensions() {
        let d = Display::parse("Physical size: 1080x2400\n", "Physical density: 420\n", 90).unwrap();
        assert_eq!(d.px, (2400, 1080));
        let d = Display::parse("Physical size: 1080x2400\n", "Physical density: 420\n", 270).unwrap();
        assert_eq!(d.px, (2400, 1080));
        let d = Display::parse("Physical size: 1080x2400\n", "Physical density: 420\n", 180).unwrap();
        assert_eq!(d.px, (1080, 2400));
    }

    #[test]
    fn round_trip() {
        let d = Display::parse("Physical size: 1080x2400\n", "Physical density: 420\n", 0).unwrap();
        for p in [(0.0, 0.0), (540.0, 1200.0), (1079.0, 2399.0), (13.5, 7.25)] {
            let back = d.to_px(d.to_dp(p));
            assert!(close(back.0, p.0) && close(back.1, p.1), "{p:?} -> {back:?}");
        }
        assert_eq!(d.to_dp((420.0, 840.0)), (160.0, 320.0));
    }

    #[test]
    fn geometry_id_changes_with_rotation_and_density() {
        let wm = "Physical size: 1080x2400\n";
        let make = |density: &str, rotation| Display::parse(wm, density, rotation).unwrap().geometry();
        let base = make("Physical density: 420\n", 0);
        assert_eq!(base.id, "1080x2400@420r0");
        assert_eq!(base, make("Physical density: 420\n", 0));
        let landscape = make("Physical density: 420\n", 90);
        assert_eq!(landscape.id, "2400x1080@420r90");
        assert_ne!(base.id, landscape.id);
        let denser = make("Physical density: 420\nOverride density: 480\n", 0);
        assert_eq!(denser.id, "1080x2400@480r0");
        assert_eq!((landscape.rotation, landscape.width, landscape.height), (90, 2400.0 / 2.625, 1080.0 / 2.625));
    }

    #[test]
    fn rejects_what_it_cannot_read() {
        let ok_size = "Physical size: 1080x2400\n";
        let ok_density = "Physical density: 420\n";
        assert!(Display::parse("", ok_density, 0).is_err());
        assert!(Display::parse(ok_size, "", 0).is_err());
        assert!(Display::parse("Physical size: 1080x\n", ok_density, 0).is_err());
        assert!(Display::parse(ok_size, "Physical density: 0\n", 0).is_err());
        assert!(Display::parse(ok_size, ok_density, 45).is_err());
    }

    #[test]
    fn emulator_portrait_and_landscape() {
        let rotation = parse_rotation(EMU_PORTRAIT_DUMPSYS).unwrap();
        let d = Display::parse(EMU_PORTRAIT_SIZE, EMU_PORTRAIT_DENSITY, rotation).unwrap();
        assert_eq!(d.px, (1080, 2424));
        let rotation = parse_rotation(EMU_LANDSCAPE_DUMPSYS).unwrap();
        // The real device prints the upright size even while it lies on its side.
        assert_eq!(EMU_LANDSCAPE_SIZE, EMU_PORTRAIT_SIZE);
        let d = Display::parse(EMU_LANDSCAPE_SIZE, EMU_LANDSCAPE_DENSITY, rotation).unwrap();
        assert_eq!(d.px, (2424, 1080));
    }

    #[test]
    fn rotation_is_parsed_from_both_devices() {
        assert_eq!(parse_rotation(EMU_PORTRAIT_DUMPSYS), Some(0));
        assert_eq!(parse_rotation(EMU_LANDSCAPE_DUMPSYS), Some(90));
        assert_eq!(parse_rotation(PIXEL_PORTRAIT_DUMPSYS), Some(0));
        assert_eq!(parse_rotation(PIXEL_LANDSCAPE_DUMPSYS), Some(90));
        assert_eq!(parse_rotation("nothing here"), None);
        assert_eq!(
            parse_rotation("    mOverrideDisplayInfo=DisplayInfo{\"x\", displayId 0, rotation 7, state ON}\n"),
            None
        );
    }

    #[test]
    fn pixel_landscape() {
        // The real Pixel also prints the upright size while it lies on its side.
        assert_eq!(PIXEL_LANDSCAPE_SIZE, PIXEL_PORTRAIT_SIZE);
        let rotation = parse_rotation(PIXEL_LANDSCAPE_DUMPSYS).unwrap();
        assert_eq!(rotation, 90);
        let d = Display::parse(PIXEL_LANDSCAPE_SIZE, PIXEL_LANDSCAPE_DENSITY, rotation).unwrap();
        assert_eq!(d.px, (2400, 1080));
        let screen = d.screen();
        assert!(close(screen.width, 914.29) && close(screen.height, 411.43), "{screen:?}");
        assert_eq!(d.geometry().id, "2400x1080@420r90");
    }

    #[test]
    fn override_size_and_rotation_together() {
        let d = Display::parse(EMU_OVERRIDE_SIZE, EMU_OVERRIDE_DENSITY, 90).unwrap();
        assert_eq!(d.px, (2000, 1080));
        assert_eq!(d.screen(), ScreenSize { width: 2000.0 / 3.0, height: 360.0 });
        assert_eq!(d.geometry().id, "2000x1080@480r90");
        let d = Display::parse(EMU_OVERRIDE_SIZE, EMU_OVERRIDE_DENSITY, 270).unwrap();
        assert_eq!(d.px, (2000, 1080));
    }

    /// Android 11 (API 30) prints the name and the id in one quoted field:
    /// `DisplayInfo{"Built-in Screen, displayId 0", uniqueId "local:…", …}`; from Android 12 on
    /// it is `DisplayInfo{"Built-in Screen", displayId 0, …}`. This line was built from AOSP's
    /// `DisplayInfo.toString` of Android 11, not captured from a device.
    #[test]
    fn rotation_of_display_0_in_the_android_11_format() {
        let line = |id: &str, rotation: u8| {
            format!(
                "    mOverrideDisplayInfo=DisplayInfo{{\"Built-in Screen, displayId {id}\", uniqueId \"local:4619827259835644672\", app 2154 x 1080, real 2280 x 1080, largest app 2154 x 2154, smallest app 1080 x 1027, mode 1, defaultMode 1, modes [{{id=1, width=1080, height=2280, fps=60.0}}], colorMode 0, supportedColorModes [0], hdrCapabilities null, rotation {rotation}, density 440 (403.411 x 403.041) dpi, layerStack 0, appVsyncOff 1000000, presDeadline 16666666, type INTERNAL, address {{port=0}}, deviceProductInfo null, state ON, FLAG_SECURE, FLAG_SUPPORTS_PROTECTED_BUFFERS, removeMode 0}}\n"
            )
        };
        assert_eq!(parse_rotation(&line("0", 1)), Some(90));
        assert_eq!(parse_rotation(&line("0", 0)), Some(0));
        // Another display's id that starts or ends with 0 is not display 0.
        assert_eq!(parse_rotation(&line("01", 1)), None);
        assert_eq!(parse_rotation(&line("10", 1)), None);
        // Display 0 wins over another display listed before it, in either format.
        assert_eq!(parse_rotation(&format!("{}{}", line("10", 1), line("0", 3))), Some(270));
        let newer = "    mOverrideDisplayInfo=DisplayInfo{\"Built-in Screen\", displayId 10, rotation 1, state ON}\n";
        assert_eq!(parse_rotation(&format!("{newer}{}", line("0", 2))), Some(180));
        assert_eq!(parse_rotation("    mOverrideDisplayInfo=DisplayInfo{\"x\", displayId 01, rotation 1}\n"), None);
        // Before the window manager sets it, there is no info to read.
        assert_eq!(parse_rotation("    mOverrideDisplayInfo=null\n"), None);
    }

    /// The rotation of the built-in display (display 0) as the UI sees it, not the first
    /// orientation in the dump: a second display device listed first must not win, and the
    /// device's projection orientation (`mCurrentOrientation`) is not the logical rotation.
    #[test]
    fn rotation_is_the_logical_rotation_of_display_0() {
        let dump = "\
Display Devices: size=2
  DisplayDeviceInfo{\"Virtual\": uniqueId=\"virtual:x\", 720 x 1280, touch NONE, rotation 0, type VIRTUAL}
    mCurrentOrientation=0
  DisplayDeviceInfo{\"Built-in Screen\": uniqueId=\"local:1\", 1080 x 2400, touch INTERNAL, rotation 0, type INTERNAL}
    mCurrentOrientation=3
  Logical Displays: size=2
  Display 2:
    mDisplayId=2
    mBaseDisplayInfo=DisplayInfo{\"Virtual\", displayId 2, real 720 x 1280, rotation 0, state ON}
    mOverrideDisplayInfo=DisplayInfo{\"Virtual\", displayId 2, real 720 x 1280, rotation 0, state ON}
  Display 0:
    mDisplayId=0
    mBaseDisplayInfo=DisplayInfo{\"Built-in Screen\", displayId 0, real 1080 x 2400, rotation 0, state ON}
    mOverrideDisplayInfo=DisplayInfo{\"Built-in Screen\", displayId 0, real 2400 x 1080, rotation 1, state ON}
";
        assert_eq!(parse_rotation(dump), Some(90));
        // A dump that never names display 0's override info has no rotation to read.
        assert_eq!(parse_rotation("    mCurrentOrientation=1\n"), None);
        assert_eq!(
            parse_rotation("    mOverrideDisplayInfo=DisplayInfo{\"V\", displayId 10, rotation 1, state ON}\n"),
            None
        );
    }
}
