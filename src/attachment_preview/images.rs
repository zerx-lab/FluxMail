//! Images no platform is sure to draw, as PNG.

use std::io::Cursor;

use image::{
    DynamicImage, ImageFormat,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};

use super::{MAX_IMAGE_DIM, MAX_IMAGE_PIXELS};

/// The longest side of the PNG: past any screen, and far from the size of a
/// scan or a print layout.
const MAX_SIDE: u32 = 4_096;
const MAX_DECODED_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Convert {
    Decode(ImageFormat),
    Photoshop,
}

/// How to convert an image of type `mime`; `None` when it is shown as it is.
pub(super) fn conversion(mime: &str) -> Option<Convert> {
    Some(match mime {
        "image/tiff" => Convert::Decode(ImageFormat::Tiff),
        "image/x-tga" => Convert::Decode(ImageFormat::Tga),
        "image/x-portable-anymap" => Convert::Decode(ImageFormat::Pnm),
        "image/qoi" => Convert::Decode(ImageFormat::Qoi),
        "image/vnd.ms-dds" => Convert::Decode(ImageFormat::Dds),
        "image/vnd.adobe.photoshop" => Convert::Photoshop,
        _ => return None,
    })
}

/// The image as PNG, no longer than [`MAX_SIDE`], and its own size.
pub(super) fn to_png(bytes: &[u8], convert: Convert) -> Result<(Vec<u8>, (u32, u32)), String> {
    let image = match convert {
        Convert::Decode(format) => decode(bytes, format)?,
        Convert::Photoshop => {
            photoshop(bytes).ok_or_else(|| "Unsupported Photoshop document.".to_owned())?
        }
    };
    let size = (image.width(), image.height());
    let image = if size.0 > MAX_SIDE || size.1 > MAX_SIDE {
        image.thumbnail(MAX_SIDE, MAX_SIDE)
    } else {
        image
    };
    // PNG has no floating point, and nothing here needs 16 bits.
    let image = DynamicImage::ImageRgba8(image.into_rgba8());
    let mut png = Vec::new();
    image
        .write_with_encoder(PngEncoder::new_with_quality(
            &mut png,
            CompressionType::Fast,
            FilterType::Adaptive,
        ))
        .map_err(|error| error.to_string())?;
    Ok((png, size))
}

fn decode(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage, String> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    reader.decode().map_err(|error| error.to_string())
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    /// A section that starts with its length.
    fn skip_section(&mut self) -> Option<()> {
        let length = usize::try_from(self.u32()?).ok()?;
        self.take(length).map(|_| ())
    }
}

/// The flattened picture a Photoshop document ends with, for 8-bit gray, RGB
/// and CMYK. Its layers are not drawn.
fn photoshop(bytes: &[u8]) -> Option<DynamicImage> {
    const GRAY: u16 = 1;
    const RGB: u16 = 3;
    const CMYK: u16 = 4;

    let mut input = Input(bytes);
    if input.take(4)? != b"8BPS" || input.u16()? != 1 {
        return None;
    }
    input.take(6)?;
    let channels = usize::from(input.u16()?);
    let (height, width) = (input.u32()?, input.u32()?);
    let (depth, mode) = (input.u16()?, input.u16()?);
    let colors = match mode {
        GRAY => 1,
        RGB => 3,
        CMYK => 4,
        _ => return None,
    };
    if depth != 8
        || channels < colors
        || width == 0
        || height == 0
        || width > MAX_IMAGE_DIM
        || height > MAX_IMAGE_DIM
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
    {
        return None;
    }
    // Palette, resources and layers.
    for _ in 0..3 {
        input.skip_section()?;
    }
    let compression = input.u16()?;
    let (columns, rows) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let plane = columns.checked_mul(rows)?;
    let mut planes: Vec<Vec<u8>> = Vec::with_capacity(colors);
    match compression {
        0 => {
            for _ in 0..colors {
                planes.push(input.take(plane)?.to_vec());
            }
        }
        1 => {
            let mut lengths = Input(input.take(rows.checked_mul(channels)?.checked_mul(2)?)?);
            for _ in 0..colors {
                let mut pixels = Vec::with_capacity(plane);
                for row in 1..=rows {
                    let packed = input.take(usize::from(lengths.u16()?))?;
                    unpack_bits(packed, &mut pixels, row * columns);
                }
                planes.push(pixels);
            }
        }
        _ => return None,
    }

    let mut rgb = Vec::with_capacity(plane.checked_mul(3)?);
    let at =
        |channel: usize, pixel: usize| -> Option<u8> { planes.get(channel)?.get(pixel).copied() };
    for pixel in 0..plane {
        match mode {
            GRAY => rgb.extend([at(0, pixel)?; 3]),
            RGB => rgb.extend([at(0, pixel)?, at(1, pixel)?, at(2, pixel)?]),
            _ => {
                // Stored inverted: 255 is no ink.
                let key = u16::from(at(3, pixel)?);
                for channel in 0..3 {
                    let light = u16::from(at(channel, pixel)?) * key / 255;
                    rgb.push(u8::try_from(light).unwrap_or(u8::MAX));
                }
            }
        }
    }
    image::RgbImage::from_raw(width, height, rgb).map(DynamicImage::ImageRgb8)
}

/// Adds a PackBits row to `out`, which then holds exactly `end` bytes.
fn unpack_bits(packed: &[u8], out: &mut Vec<u8>, end: usize) {
    let mut input = Input(packed);
    while out.len() < end {
        let Some([control]) = input.take(1) else {
            break;
        };
        let control = usize::from(*control);
        match control {
            0..=127 => {
                let Some(run) = input.take(control + 1) else {
                    break;
                };
                out.extend_from_slice(run);
            }
            128 => {}
            _ => {
                let Some([value]) = input.take(1) else {
                    break;
                };
                out.extend(std::iter::repeat_n(*value, 257 - control));
            }
        }
    }
    out.resize(end, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(mode: u16, channels: u16, compression: u16, data: &[u8]) -> Vec<u8> {
        let mut file = b"8BPS\0\x01\0\0\0\0\0\0".to_vec();
        file.extend(channels.to_be_bytes());
        file.extend(1_u32.to_be_bytes());
        file.extend(3_u32.to_be_bytes());
        file.extend(8_u16.to_be_bytes());
        file.extend(mode.to_be_bytes());
        file.extend([0; 12]);
        file.extend(compression.to_be_bytes());
        file.extend(data);
        file
    }

    #[test]
    fn a_photoshop_document_shows_its_flattened_picture() {
        // Three pixels in one row, the second channel as a run.
        let packed = [
            &[0, 4, 0, 2, 0, 4][..],
            &[2, 10, 20, 30],
            &[254, 7],
            &[2, 1, 2, 3],
        ]
        .concat();
        let rgb = photoshop(&document(3, 3, 1, &packed)).unwrap().into_rgb8();
        assert_eq!(rgb.dimensions(), (3, 1));
        assert_eq!(rgb.into_raw(), [10, 7, 1, 20, 7, 2, 30, 7, 3]);

        // White, black by its key, and pure cyan.
        let ink = [255, 255, 0, 255, 255, 255, 255, 255, 255, 255, 0, 255];
        let cmyk = photoshop(&document(4, 4, 0, &ink)).unwrap().into_rgb8();
        assert_eq!(cmyk.into_raw(), [255, 255, 255, 0, 0, 0, 0, 255, 255]);

        assert!(photoshop(&document(3, 3, 0, &[1, 2])).is_none());
    }

    #[test]
    fn a_tiff_becomes_a_png_of_the_same_picture() {
        let picture = image::RgbImage::from_fn(5, 4, |x, _| {
            image::Rgb([u8::try_from(x * 40).unwrap(), 9, 200])
        });
        let mut tiff = Cursor::new(Vec::new());
        picture.write_to(&mut tiff, ImageFormat::Tiff).unwrap();
        let (png, size) = to_png(tiff.get_ref(), conversion("image/tiff").unwrap()).unwrap();
        assert_eq!(size, (5, 4));
        let shown = image::load_from_memory_with_format(&png, ImageFormat::Png).unwrap();
        assert_eq!(shown.into_rgb8(), picture);
    }
}
