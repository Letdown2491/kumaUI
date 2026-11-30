//! The shared design scale: the sizes the apps draw with, so that two
//! surfaces meant to match cannot drift apart. Colors are the palette's
//! job; this is everything else.
//!
//! There is no elevation step. Surfaces are flush: they separate by
//! color and by space, never by a shadow.

/// The least contrast (WCAG) text may have with what is behind it.
pub const MIN_CONTRAST: f32 = 4.5;

/// Text sizes. Display text (a lock screen clock, a temperature) sets
/// its own.
pub const TEXT_LABEL: f32 = 11.;
pub const TEXT_SMALL: f32 = 12.;
pub const TEXT_BODY: f32 = 13.;
pub const TEXT_HEADING: f32 = 14.;
pub const TEXT_TITLE: f32 = 18.;

/// Spacing, in steps of 4.
pub const SPACE_XS: f32 = 4.;
pub const SPACE_SM: f32 = 8.;
pub const SPACE_MD: f32 = 12.;
pub const SPACE_LG: f32 = 16.;
pub const SPACE_XL: f32 = 20.;

/// Corners: controls, then cards and art inside a surface, then
/// surfaces themselves.
pub const RADIUS_CONTROL: f32 = 8.;
pub const RADIUS_INNER: f32 = 12.;
pub const RADIUS_SURFACE: f32 = 16.;

/// How thick a progress bar or level is.
pub const TRACK: f32 = 6.;
