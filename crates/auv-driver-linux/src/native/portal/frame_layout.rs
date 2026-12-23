//! Geometry and RGBA conversion of one raw video frame inside a mapped
//! PipeWire SHM buffer.

use auv_driver_common::error::DriverResult;
use pipewire::spa;

use crate::error::backend;

/// Validated geometry of one frame inside a mapped buffer.
#[derive(Clone, Copy, Debug)]
pub(super) struct FrameLayout {
  offset: usize,
  stride: usize,
  width: usize,
  height: usize,
  bytes_per_pixel: usize,
  format: spa::param::video::VideoFormat,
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

  /// Copies the frame region of `source` into `bytes`, replacing its contents
  /// but reusing its allocation, and returns the layout of the copy.
  pub(super) fn copy_frame(&self, source: &[u8], bytes: &mut Vec<u8>) -> Self {
    bytes.clear();
    bytes.extend_from_slice(&source[self.offset..self.end()]);
    Self { offset: 0, ..*self }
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
    for y in 0..self.height {
      let source_row = self.offset + y * self.stride;
      let dest_row = y * self.width * 4;
      for x in 0..self.width {
        let source_pixel = source_row + x * self.bytes_per_pixel;
        let dest_pixel = dest_row + x * 4;
        write_rgba_pixel(self.format, &source[source_pixel..source_pixel + self.bytes_per_pixel], &mut rgba[dest_pixel..dest_pixel + 4])?;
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

/// The mapped bytes of one buffer plane with its validated frame layout.
pub(super) fn mapped_frame(data: &mut spa::buffer::Data, format: spa::param::video::VideoInfoRaw) -> DriverResult<(&[u8], FrameLayout)> {
  let (offset, stride) = (data.chunk().offset(), data.chunk().stride());
  let source = data.data().ok_or_else(|| backend("PipeWire frame buffer is not memory-mapped"))?;
  let layout = FrameLayout::new(format, offset, stride, source.len())?;
  Ok((source, layout))
}

fn pipewire_bytes_per_pixel(format: spa::param::video::VideoFormat) -> DriverResult<usize> {
  if format == spa::param::video::VideoFormat::RGB || format == spa::param::video::VideoFormat::BGR {
    Ok(3)
  } else if format == spa::param::video::VideoFormat::RGBx
    || format == spa::param::video::VideoFormat::RGBA
    || format == spa::param::video::VideoFormat::BGRx
    || format == spa::param::video::VideoFormat::BGRA
    || format == spa::param::video::VideoFormat::xRGB
  {
    Ok(4)
  } else {
    Err(backend(format!("unsupported PipeWire raw video format {format:?}")))
  }
}

fn write_rgba_pixel(format: spa::param::video::VideoFormat, source: &[u8], dest: &mut [u8]) -> DriverResult<()> {
  if format == spa::param::video::VideoFormat::RGB {
    dest.copy_from_slice(&[source[0], source[1], source[2], 255]);
  } else if format == spa::param::video::VideoFormat::BGR {
    dest.copy_from_slice(&[source[2], source[1], source[0], 255]);
  } else if format == spa::param::video::VideoFormat::RGBx {
    dest.copy_from_slice(&[source[0], source[1], source[2], 255]);
  } else if format == spa::param::video::VideoFormat::RGBA {
    dest.copy_from_slice(&[source[0], source[1], source[2], source[3]]);
  } else if format == spa::param::video::VideoFormat::BGRx {
    dest.copy_from_slice(&[source[2], source[1], source[0], 255]);
  } else if format == spa::param::video::VideoFormat::BGRA {
    dest.copy_from_slice(&[source[2], source[1], source[0], source[3]]);
  } else if format == spa::param::video::VideoFormat::xRGB {
    dest.copy_from_slice(&[source[1], source[2], source[3], 255]);
  } else {
    return Err(backend(format!("unsupported PipeWire raw video format {format:?}")));
  }
  Ok(())
}

#[cfg(test)]
#[path = "frame_layout_test.rs"]
mod tests;
