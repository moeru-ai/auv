//! Geometry and RGBA conversion of one raw video frame inside a mapped
//! PipeWire SHM buffer.

use auv_driver_common::error::DriverResult;
use pipewire::spa;
use spa::param::video::VideoFormat;

use crate::error::backend;

/// A pixel region inside one frame buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PixelRect {
  pub(super) x: u32,
  pub(super) y: u32,
  pub(super) width: u32,
  pub(super) height: u32,
}

/// Validated geometry of one frame inside a mapped buffer.
#[derive(Clone, Copy, Debug)]
pub(super) struct FrameLayout {
  offset: usize,
  stride: usize,
  width: usize,
  height: usize,
  bytes_per_pixel: usize,
  format: VideoFormat,
}

impl FrameLayout {
  pub(super) fn new(format: spa::param::video::VideoInfoRaw, offset: u32, stride: i32, available: usize) -> DriverResult<Self> {
    let size = format.size();
    if size.width == 0 || size.height == 0 {
      return Err(backend("PipeWire stream reported empty video size"));
    }
    let video_format = format.format();
    let bytes_per_pixel = pipewire_bytes_per_pixel(video_format)?;
    if stride <= 0 {
      return Err(backend(format!("unsupported PipeWire frame stride {stride}")));
    }
    let layout = Self {
      offset: usize::try_from(offset).map_err(|error| backend(format!("invalid PipeWire frame offset: {error}")))?,
      stride: usize::try_from(stride).map_err(|error| backend(format!("invalid PipeWire frame stride: {error}")))?,
      width: usize::try_from(size.width).map_err(|error| backend(format!("invalid PipeWire frame width: {error}")))?,
      height: usize::try_from(size.height).map_err(|error| backend(format!("invalid PipeWire frame height: {error}")))?,
      bytes_per_pixel,
      format: video_format,
    };
    let required = layout.checked_end()?;
    if required > available {
      return Err(backend(format!("PipeWire frame buffer is too small: need {required} bytes, have {available}")));
    }
    Ok(layout)
  }

  fn checked_end(&self) -> DriverResult<usize> {
    let row_bytes = self.width.checked_mul(self.bytes_per_pixel).ok_or_else(|| backend("PipeWire frame row size overflowed"))?;
    if self.stride < row_bytes {
      return Err(backend("PipeWire frame stride is smaller than its pixel row"));
    }
    self
      .offset
      .checked_add(self.stride.checked_mul(self.height - 1).ok_or_else(|| backend("PipeWire frame stride overflowed"))?)
      .and_then(|start| start.checked_add(row_bytes))
      .ok_or_else(|| backend("PipeWire frame bounds overflowed"))
  }

  /// End of the last pixel row; `new` already checked it fits the buffer.
  fn end(&self) -> usize {
    self.offset + self.stride * (self.height - 1) + self.width * self.bytes_per_pixel
  }

  /// Copies the rows of `region` into packed bytes and returns them with
  /// their layout (no padding, offset 0).
  pub(super) fn copy_region(&self, source: &[u8], region: PixelRect) -> DriverResult<(Vec<u8>, FrameLayout)> {
    let (x, y, width, height) = (region.x as usize, region.y as usize, region.width as usize, region.height as usize);
    if width == 0 || height == 0 || x + width > self.width || y + height > self.height {
      return Err(backend(format!("crop {region:?} is outside the {}x{} frame", self.width, self.height)));
    }
    if self.end() > source.len() {
      return Err(backend(format!("PipeWire frame buffer is too small: need {} bytes, have {}", self.end(), source.len())));
    }
    let row_bytes = width * self.bytes_per_pixel;
    let mut bytes = Vec::with_capacity(row_bytes * height);
    for row in y..y + height {
      let start = self.offset + row * self.stride + x * self.bytes_per_pixel;
      bytes.extend_from_slice(&source[start..start + row_bytes]);
    }
    Ok((
      bytes,
      FrameLayout {
        offset: 0,
        stride: row_bytes,
        width,
        height,
        ..*self
      },
    ))
  }

  pub(super) fn convert(&self, source: &[u8]) -> DriverResult<image::RgbaImage> {
    let image_len = self
      .width
      .checked_mul(self.height)
      .and_then(|pixels| pixels.checked_mul(4))
      .ok_or_else(|| backend("PipeWire RGBA image size overflowed"))?;
    if self.end() > source.len() {
      return Err(backend(format!("PipeWire frame buffer is too small: need {} bytes, have {}", self.end(), source.len())));
    }
    let mut rgba = vec![0; image_len];
    // Select a fixed channel permutation outside the pixel loop so LLVM can
    // vectorize it. The source may omit padding after its final row.
    let rows = source[self.offset..self.end()].chunks(self.stride);
    for (row, dest) in rows.zip(rgba.chunks_exact_mut(self.width * 4)) {
      let row = &row[..self.width * self.bytes_per_pixel];
      let dest = dest.as_chunks_mut::<4>().0;
      let format = self.format;
      if format == VideoFormat::RGBA {
        dest.copy_from_slice(row.as_chunks::<4>().0);
      } else if format == VideoFormat::BGRA {
        convert_row(row, dest, |[b, g, r, a]| [r, g, b, a]);
      } else if format == VideoFormat::BGRx {
        convert_row(row, dest, |[b, g, r, _]| [r, g, b, 255]);
      } else if format == VideoFormat::RGBx {
        convert_row(row, dest, |[r, g, b, _]| [r, g, b, 255]);
      } else if format == VideoFormat::xRGB {
        convert_row(row, dest, |[_, r, g, b]| [r, g, b, 255]);
      } else if format == VideoFormat::RGB {
        convert_row(row, dest, |[r, g, b]| [r, g, b, 255]);
      } else if format == VideoFormat::BGR {
        convert_row(row, dest, |[b, g, r]| [r, g, b, 255]);
      } else {
        return Err(backend(format!("unsupported PipeWire raw video format {format:?}")));
      }
    }
    image::RgbaImage::from_raw(
      u32::try_from(self.width).expect("width came from u32"),
      u32::try_from(self.height).expect("height came from u32"),
      rgba,
    )
    .ok_or_else(|| backend("failed to build RGBA image from PipeWire frame"))
  }
}

fn pipewire_bytes_per_pixel(format: VideoFormat) -> DriverResult<usize> {
  if format == VideoFormat::RGB || format == VideoFormat::BGR {
    Ok(3)
  } else if format == VideoFormat::RGBx
    || format == VideoFormat::RGBA
    || format == VideoFormat::BGRx
    || format == VideoFormat::BGRA
    || format == VideoFormat::xRGB
  {
    Ok(4)
  } else {
    Err(backend(format!("unsupported PipeWire raw video format {format:?}")))
  }
}

/// Writes one row of `N`-byte source pixels as RGBA through a fixed channel
/// permutation.
fn convert_row<const N: usize>(row: &[u8], dest: &mut [[u8; 4]], rgba: impl Fn([u8; N]) -> [u8; 4]) {
  for (&pixel, out) in row.as_chunks::<N>().0.iter().zip(dest) {
    *out = rgba(pixel);
  }
}

#[cfg(test)]
#[path = "frame_layout_test.rs"]
mod tests;
