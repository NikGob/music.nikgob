//! Liquid Glass's palette: no colour from the cover anywhere on the page or
//! the glass. Neutral greys for every surface, Apple's label greys, one
//! accent (Apple Music's red) for active icons, the like and small marks;
//! the containers Material fills with colour are neutral fills here.

use egui::Color32;

use crate::ColorScheme;

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// The neutral scheme over `base` (its error roles are kept).
pub fn scheme(base: &ColorScheme, dark: bool) -> ColorScheme {
    let n = if dark { DARK } else { LIGHT };
    ColorScheme {
        error: base.error,
        on_error: base.on_error,
        error_container: base.error_container,
        on_error_container: base.on_error_container,
        ..n
    }
}

const DARK: ColorScheme = ColorScheme {
    primary: hex(0xFF375F),
    on_primary: hex(0xFFFFFF),
    primary_container: hex(0x2C2C2E),
    on_primary_container: hex(0xF5F5F7),
    secondary: hex(0xAEAEB2),
    on_secondary: hex(0x1C1C1E),
    secondary_container: hex(0x2C2C2E),
    on_secondary_container: hex(0xF5F5F7),
    tertiary: hex(0xD1D1D6),
    on_tertiary: hex(0x1C1C1E),
    tertiary_container: hex(0x3A3A3C),
    on_tertiary_container: hex(0xF5F5F7),
    error: hex(0xFF453A),
    on_error: hex(0xFFFFFF),
    error_container: hex(0x5C1A16),
    on_error_container: hex(0xFFDAD6),
    surface: hex(0x101011),
    surface_dim: hex(0x0E0E10),
    surface_bright: hex(0x2C2C2E),
    surface_container_lowest: hex(0x0A0A0B),
    surface_container_low: hex(0x161618),
    surface_container: hex(0x1C1C1E),
    surface_container_high: hex(0x242426),
    surface_container_highest: hex(0x2C2C2E),
    on_surface: hex(0xF5F5F7),
    on_surface_variant: hex(0xA1A1A6),
    outline: hex(0x6E6E73),
    outline_variant: hex(0x3A3A3C),
    inverse_surface: hex(0xF5F5F7),
    inverse_on_surface: hex(0x1C1C1E),
    inverse_primary: hex(0xFA2D48),
    primary_fixed: hex(0xFFD9DF),
    primary_fixed_dim: hex(0xFFB1BF),
    on_primary_fixed: hex(0x3F0011),
    on_primary_fixed_variant: hex(0x8F0026),
    secondary_fixed: hex(0xE5E5EA),
    secondary_fixed_dim: hex(0xC7C7CC),
    on_secondary_fixed: hex(0x1C1C1E),
    on_secondary_fixed_variant: hex(0x48484A),
    tertiary_fixed: hex(0xE5E5EA),
    tertiary_fixed_dim: hex(0xC7C7CC),
    on_tertiary_fixed: hex(0x1C1C1E),
    on_tertiary_fixed_variant: hex(0x48484A),
    scrim: hex(0x000000),
    shadow: hex(0x000000),
};

const LIGHT: ColorScheme = ColorScheme {
    primary: hex(0xFA2D48),
    on_primary: hex(0xFFFFFF),
    primary_container: hex(0xE9E9EE),
    on_primary_container: hex(0x1D1D1F),
    secondary: hex(0x6E6E73),
    on_secondary: hex(0xFFFFFF),
    secondary_container: hex(0xE9E9EE),
    on_secondary_container: hex(0x1D1D1F),
    tertiary: hex(0x48484A),
    on_tertiary: hex(0xFFFFFF),
    tertiary_container: hex(0xE5E5EA),
    on_tertiary_container: hex(0x1D1D1F),
    error: hex(0xD70015),
    on_error: hex(0xFFFFFF),
    error_container: hex(0xFFDAD6),
    on_error_container: hex(0x410002),
    surface: hex(0xFFFFFF),
    surface_dim: hex(0xEBEBF0),
    surface_bright: hex(0xFFFFFF),
    surface_container_lowest: hex(0xFFFFFF),
    surface_container_low: hex(0xF7F7F9),
    surface_container: hex(0xF2F2F5),
    surface_container_high: hex(0xECECEF),
    surface_container_highest: hex(0xE6E6EB),
    on_surface: hex(0x1D1D1F),
    on_surface_variant: hex(0x6E6E73),
    outline: hex(0x8E8E93),
    outline_variant: hex(0xD1D1D6),
    inverse_surface: hex(0x1C1C1E),
    inverse_on_surface: hex(0xF5F5F7),
    inverse_primary: hex(0xFF375F),
    primary_fixed: hex(0xFFD9DF),
    primary_fixed_dim: hex(0xFFB1BF),
    on_primary_fixed: hex(0x3F0011),
    on_primary_fixed_variant: hex(0x8F0026),
    secondary_fixed: hex(0xE5E5EA),
    secondary_fixed_dim: hex(0xC7C7CC),
    on_secondary_fixed: hex(0x1C1C1E),
    on_secondary_fixed_variant: hex(0x48484A),
    tertiary_fixed: hex(0xE5E5EA),
    tertiary_fixed_dim: hex(0xC7C7CC),
    on_tertiary_fixed: hex(0x1C1C1E),
    on_tertiary_fixed_variant: hex(0x48484A),
    scrim: hex(0x000000),
    shadow: hex(0x000000),
};
