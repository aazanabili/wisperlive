//! Pure floating recording-indicator geometry & animation state (`indicator.py` parity).

/// Square floating pill canvas size (`46x46` px, `indicator.py` L25-33).
pub const INDICATOR_CANVAS_PX: i32 = 46;
/// Vertical offset above bottom of primary display (`112` px, `indicator.py` L56).
pub const INDICATOR_BOTTOM_OFFSET_PX: i32 = 112;
/// Frame tick cadence (`40` ms, `indicator.py` L117).
pub const INDICATOR_TICK_MS: u64 = 40;
/// Phase advance per frame (`0.14`, `indicator.py` L99).
pub const INDICATOR_PHASE_STEP: f64 = 0.14;
/// Sweeping arc extent (`120` deg, `indicator.py` L112).
pub const INDICATOR_ARC_EXTENT_DEG: i32 = 120;
/// Win32 `SystemParametersInfoW` reduced-motion flag (`indicator.py` L16).
pub const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndicatorPosition {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndicatorFrame {
    pub outer_radius: i32,
    pub core_radius: i32,
    pub arc_start_deg: i32,
    pub arc_extent_deg: i32,
    pub animated: bool,
}

/// Center horizontally and place `112` px above bottom, clamped non-negative (`indicator.py` L55-57).
pub fn compute_position(screen_width: i32, screen_height: i32) -> IndicatorPosition {
    let x = ((screen_width.saturating_sub(INDICATOR_CANVAS_PX)) / 2).max(0);
    let y = screen_height
        .saturating_sub(INDICATOR_BOTTOM_OFFSET_PX)
        .max(0);
    IndicatorPosition {
        x,
        y,
        width: INDICATOR_CANVAS_PX,
        height: INDICATOR_CANVAS_PX,
    }
}

/// Frame-phase accumulator with explicit reduced-motion toggle (`indicator.py` L95-116).
#[derive(Debug, Clone, Default)]
pub struct IndicatorState {
    phase: f64,
}

impl IndicatorState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.phase = 0.0;
    }

    pub fn step(&mut self, animations_enabled: bool) -> IndicatorFrame {
        if !animations_enabled {
            self.phase = 0.0;
            return IndicatorFrame {
                outer_radius: 18,
                core_radius: 8,
                arc_start_deg: 0,
                arc_extent_deg: INDICATOR_ARC_EXTENT_DEG,
                animated: false,
            };
        }
        self.phase += INDICATOR_PHASE_STEP;
        let pulse = (self.phase.sin() + 1.0) * 0.5;
        let outer_radius = 18 + (pulse * 3.0) as i32;
        let core_radius = 8 + (pulse * 2.0) as i32;
        let arc_start_deg = ((self.phase * 38.0) as i32).rem_euclid(360);
        IndicatorFrame {
            outer_radius,
            core_radius,
            arc_start_deg,
            arc_extent_deg: INDICATOR_ARC_EXTENT_DEG,
            animated: true,
        }
    }
}
