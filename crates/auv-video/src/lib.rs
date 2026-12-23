//! Pure-Rust helpers for encoded video: H.264 bitstream handling and a
//! fragmented MP4 writer.
//!
//! Platform encoders hand the Runner H.264 access units in Annex B form.
//! [`h264`] splits and inspects those units, and [`fmp4`] muxes them as-is into
//! a fragmented MP4 without re-encoding. Nothing here links FFmpeg, a platform
//! SDK, or an async runtime, so drivers and the Runner can share it.

pub mod fmp4;
pub mod h264;
