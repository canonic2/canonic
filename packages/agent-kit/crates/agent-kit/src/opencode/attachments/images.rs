//! Optional still-image processing for prompt admission and tool reads.
//! On conversion only the first frame is retained. Decode untrusted
//! media under a separate host memory and execution budget.
use super::{Attachment, Error};
use crate::opencode::{config::Settings, tools::read};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, imageops::FilterType};
use std::{borrow::Cow, io::Cursor};

#[derive(Clone, Copy)]
pub struct Policy {
    pub resize: bool,
    pub width: u32,
    pub height: u32,
    pub encoded_bytes: usize,
}

pub struct Output<'a> {
    pub mime: &'static str,
    pub bytes: Cow<'a, [u8]>,
}

fn decode(bytes: &[u8], memory: u64) -> Result<DynamicImage, Error> {
    let mut limits = Limits::default();
    limits.max_alloc = Some(memory);
    let edge = u32::try_from(memory).unwrap_or(u32::MAX);
    limits.max_image_width = Some(edge);
    limits.max_image_height = Some(edge);
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| Error::Binary)?;
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(|_| Error::Binary)?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || decoder.total_bytes() > memory
        || u64::from(w) * u64::from(h) > memory / 4
    {
        return Err(Error::Limit);
    }
    DynamicImage::from_decoder(decoder).map_err(|_| Error::Binary)
}

fn encode(image: &DynamicImage, format: ImageFormat) -> Result<Vec<u8>, Error> {
    let mut cursor = Cursor::new(Vec::new());
    let converted;
    let input = if format == ImageFormat::Jpeg {
        converted = DynamicImage::ImageRgb8(image.to_rgb8());
        &converted
    } else {
        image
    };
    input
        .write_to(&mut cursor, format)
        .map_err(|_| Error::Binary)?;
    Ok(cursor.into_inner())
}

impl Policy {
    #[must_use]
    pub fn preset() -> Self {
        Self {
            resize: true,
            width: 2000,
            height: 2000,
            encoded_bytes: 5_242_880,
        }
    }

    /// # Errors
    /// Rejects invalid flags, dimensions and encoded budgets.
    pub fn configured(settings: &Settings) -> Result<Self, Error> {
        let Some(media) = settings.values().get("media") else {
            return Ok(Self::preset());
        };
        let Some(value) = media.as_object().ok_or(Error::Input)?.get("image") else {
            return Ok(Self::preset());
        };
        let fields = value.as_object().ok_or(Error::Input)?;
        let mut policy = Self::preset();
        let positive = |name: &str| {
            fields
                .get(name)
                .map(|n| n.as_u64().filter(|v| *v > 0).ok_or(Error::Input))
                .transpose()
        };
        if let Some(flag) = fields.get("auto_resize") {
            policy.resize = flag.as_bool().ok_or(Error::Input)?;
        }
        if let Some(n) = positive("max_width")? {
            policy.width = u32::try_from(n).map_err(|_| Error::Input)?;
        }
        if let Some(n) = positive("max_height")? {
            policy.height = u32::try_from(n).map_err(|_| Error::Input)?;
        }
        if let Some(n) = positive("max_base64_bytes")? {
            policy.encoded_bytes = usize::try_from(n).map_err(|_| Error::Input)?;
        }
        Ok(policy)
    }

    fn fits(&self, len: usize) -> bool {
        len.div_ceil(3) <= self.encoded_bytes / 4
    }

    /// Process authorized source bytes from a prompt or a tool. Apply
    /// the source limit before calling this function. The memory argument
    /// bounds decoded pixels and requests a decoder allocation limit.
    /// Allow additional space for processing, output and codec overhead.
    ///
    /// # Errors
    /// Rejects invalid or oversized images, unsupported types and an
    /// output budget that cannot accommodate even a single pixel.
    pub fn process<'a>(&self, bytes: &'a [u8], memory: u64) -> Result<Output<'a>, Error> {
        if self.width == 0 || self.height == 0 || self.encoded_bytes == 0 || memory == 0 {
            return Err(Error::Input);
        }
        let mime = read::media(bytes)
            .filter(|s| s.starts_with("image/"))
            .ok_or(Error::Binary)?;
        let mut image = decode(bytes, memory)?;
        let large = image.width() > self.width || image.height() > self.height;
        if !large && self.fits(bytes.len()) {
            return Ok(Output {
                mime,
                bytes: Cow::Borrowed(bytes),
            });
        }
        if !self.resize {
            return Err(Error::Limit);
        }
        if large {
            image = image.resize(self.width, self.height, FilterType::Triangle);
        }
        loop {
            for (mime, format) in [
                ("image/png", ImageFormat::Png),
                ("image/jpeg", ImageFormat::Jpeg),
            ] {
                let data = encode(&image, format)?;
                if self.fits(data.len()) {
                    return Ok(Output {
                        mime,
                        bytes: Cow::Owned(data),
                    });
                }
            }
            let (w, h) = (image.width(), image.height());
            if w == 1 && h == 1 {
                return Err(Error::Limit);
            }
            let shrink = |n: u32| (n - n.div_ceil(4)).max(1);
            image = image.resize(shrink(w), shrink(h), FilterType::Triangle);
        }
    }
}

impl Attachment {
    /// Apply the shared policy before persisting an admitted image.
    /// Text, directories, PDFs and unknown binaries are unchanged.
    ///
    /// # Errors
    /// Leaves the attachment intact if validation or conversion fails.
    pub fn normalize(&mut self, policy: &Policy, memory: u64) -> Result<(), Error> {
        if self.mime.starts_with("image/") {
            let output = policy.process(&self.data, memory)?;
            self.mime = output.mime;
            if let Cow::Owned(data) = output.bytes {
                self.data = data;
            }
        }
        Ok(())
    }
}
