//! Making sample descriptions, and writing them to a file.

use crate::boxes::{boxes, put_box, put_u32s};
use crate::description::{Media, Stored, Units, codec_of};
use crate::{
    AudioInfo, Codec, Error, Format, FourCc, PcmFormat, Result, SampleDescription, VideoInfo,
};

/// An entry of the `stsd` box, ready to be written.
pub(crate) struct Entry {
    pub format: [u8; 4],
    pub contents: Vec<u8>,
    /// Version that the `stsd` box needs.
    pub table_version: u8,
    /// If the samples are uncompressed audio or similar.
    pub units: Option<Units>,
}

/// # Making descriptions
///
/// What there is to say about samples from an encoder. To copy a track, take
/// the descriptions it has.
impl SampleDescription {
    /// Describes pictures. `config` is what [`SampleDescription::config`] returns
    /// for this codec, or empty if there is none. For H.264 that is the
    /// `AVCDecoderConfigurationRecord`, not NAL units with start codes.
    ///
    /// ProRes is taken for ProRes 422. For others, see
    /// [`SampleDescription::with_format`].
    pub fn for_video(codec: Codec, config: &[u8], width: u32, height: u32) -> SampleDescription {
        let info = VideoInfo {
            width,
            height,
            pixel_aspect: (1, 1),
        };
        SampleDescription::from_parts(codec, config, Media::Video(info))
    }

    /// Describes compressed sound. `config` is what
    /// [`SampleDescription::config`] returns for this codec, or empty if there is
    /// none. For AAC that is the `AudioSpecificConfig`.
    pub fn for_audio(
        codec: Codec,
        config: &[u8],
        channels: u32,
        sample_rate: u32,
    ) -> SampleDescription {
        let info = AudioInfo {
            channels,
            sample_rate,
            pcm: None,
        };
        SampleDescription::from_parts(codec, config, Media::Audio(info))
    }

    /// Describes uncompressed sound.
    pub fn for_pcm(pcm: PcmFormat, channels: u32, sample_rate: u32) -> SampleDescription {
        let info = AudioInfo {
            channels,
            sample_rate,
            pcm: Some(pcm),
        };
        SampleDescription::from_parts(Codec::Pcm, &[], Media::Audio(info))
    }

    fn from_parts(codec: Codec, config: &[u8], media: Media) -> SampleDescription {
        SampleDescription {
            format: FourCc(usual_format(codec, Format::Mov).unwrap_or(*b"\0\0\0\0")),
            codec,
            config: Some(config)
                .filter(|config| !config.is_empty())
                .map(<[u8]>::to_vec),
            media,
            extensions: Vec::new(),
            stored: None,
            is_external: false,
            units: None,
        }
    }

    /// Chooses another type than the usual one for the codec, such as `hev1`
    /// for HEVC or `apch` for ProRes 422 HQ.
    ///
    /// This and the other `with_` methods are for descriptions that do not come
    /// from a file.
    pub fn with_format(mut self, format: FourCc) -> SampleDescription {
        self.format = format;
        self
    }

    /// Sets the width and height of a pixel in relation to each other.
    pub fn with_pixel_aspect(mut self, width: u32, height: u32) -> SampleDescription {
        if let Media::Video(video) = &mut self.media {
            video.pixel_aspect = (width, height);
            let mut contents = Vec::new();
            put_u32s(&mut contents, &[width, height]);
            return self.with_extension(FourCc(*b"pasp"), &contents);
        }
        self
    }

    /// Adds another box, for example `colr` for the color space. `contents` is
    /// without the box header.
    pub fn with_extension(mut self, kind: FourCc, contents: &[u8]) -> SampleDescription {
        put_box(&mut self.extensions, &kind.0, |out| out.extend(contents));
        self
    }

    /// Whether it needs the handler `sbtl`, which both formats have.
    pub(crate) fn is_timed_text(&self) -> bool {
        self.format.0 == *b"tx3g"
    }

    /// Makes the entry for a file. One that comes from a file of the same format
    /// stays as it is. `timescale` is that of the track.
    pub(crate) fn entry(&self, format: Format, timescale: u32) -> Result<Entry> {
        if self.is_external {
            return Err(Error::Unsupported("the data is in another file"));
        }
        // What is needed for decryption is not only in the description.
        if self.format.0.starts_with(b"enc") || self.format.0.starts_with(b"drm") {
            return Err(Error::Unsupported("writing encrypted tracks"));
        }
        if let Some(stored) = &self.stored {
            if stored.format == format || self.is_timed_text() {
                return self.stored_entry(stored);
            }
        } else if self.format.0 != *b"\0\0\0\0" && codec_of(&self.format.0, None) != self.codec {
            return Err(Error::InvalidInput("the type is not for this codec"));
        }
        let has_start_code =
            |config: &[u8]| config.starts_with(&[0, 0, 1]) || config.starts_with(&[0, 0, 0, 1]);
        if matches!(self.codec, Codec::H264 | Codec::Hevc)
            && self.config().is_some_and(has_start_code)
        {
            return Err(Error::InvalidInput(
                "the configuration has start codes instead of `avcC` or `hvcC`",
            ));
        }
        match &self.media {
            Media::Video(video) => self.video_entry(video, format),
            Media::Audio(audio) => {
                let mut audio = audio.clone();
                // MP4 files often have no rate if it is over 65535.
                if self.stored.is_some() && audio.sample_rate == 0 {
                    audio.sample_rate = timescale;
                }
                self.audio_entry(&audio, format)
            }
            Media::Other => Err(Error::Unsupported("this kind of track in this format")),
        }
    }

    fn stored_entry(&self, stored: &Stored) -> Result<Entry> {
        let mut contents = stored.entry.clone();
        // All data is in the file itself, which is the only data reference.
        let reference = contents.get_mut(6..8).ok_or(Error::UnexpectedEnd)?;
        reference.copy_from_slice(&[0, 1]);
        if self.units.is_some_and(|units| units.bytes == 0) {
            return Err(Error::Unsupported("sound without a known size"));
        }
        Ok(Entry {
            format: self.format.0,
            contents,
            table_version: stored.table_version,
            units: self.units,
        })
    }

    /// The type for a format: the same one if possible.
    fn target_format(&self, format: Format) -> Result<[u8; 4]> {
        let usual = usual_format(self.codec, format)?;
        // Others need more than another type.
        let is_plain_jpeg = matches!(&self.format.0, b"jpeg" | b"mp4v");
        if self.codec == Codec::Jpeg && format == Format::Mp4 && !is_plain_jpeg {
            return Err(Error::Unsupported("this kind of JPEG in MP4"));
        }
        let can_stay = match self.codec {
            Codec::H264 | Codec::Hevc | Codec::Av1 | Codec::ProRes => self.format.0 != *b"mp4v",
            Codec::Dts => format == Format::Mp4 && self.format.0.starts_with(b"dts"),
            _ => false,
        };
        Ok(match can_stay {
            true => self.format.0,
            false => usual,
        })
    }

    /// The configuration, for codecs that cannot do without one.
    fn need_config(&self) -> Result<&[u8]> {
        self.config().ok_or(Error::InvalidInput(
            "the configuration of the decoder is missing",
        ))
    }

    fn video_entry(&self, video: &VideoInfo, format: Format) -> Result<Entry> {
        let target = self.target_format(format)?;
        let size = |size: u32| match u16::try_from(size) {
            Ok(0) => Err(Error::InvalidInput("pictures without a size")),
            Ok(size) => Ok(size.to_be_bytes()),
            Err(_) => Err(Error::Unsupported("pictures with over 65535 pixels a side")),
        };
        let mut out = entry_start();
        out.extend([0; 16]);
        out.extend(size(video.width)?);
        out.extend(size(video.height)?);
        // 72 pixels per inch, one picture per sample, no name for the encoder,
        // 24 bits, no color table.
        put_u32s(&mut out, &[0x48_0000, 0x48_0000, 0]);
        out.extend([0, 1]);
        out.extend([0; 32]);
        out.extend([0, 24, 0xff, 0xff]);

        let config: Option<&[u8; 4]> = match self.codec {
            Codec::H264 => Some(b"avcC"),
            Codec::Hevc => Some(b"hvcC"),
            Codec::Av1 => Some(b"av1C"),
            Codec::Vp8 | Codec::Vp9 => Some(b"vpcC"),
            Codec::H263 if format == Format::Mp4 => Some(b"d263"),
            _ => None,
        };
        if let Some(kind) = config {
            let config = self.need_config()?;
            put_box(&mut out, kind, |out| out.extend(config));
        }
        if target == *b"mp4v" {
            self.put_esds(&mut out, video_object_type(self.codec)?, 0x11)?;
        }
        for (kind, contents) in boxes(&self.extensions) {
            match &kind {
                b"esds" => {}
                kind if Some(kind) == config => {}
                // Only for MOV: gamma, and the order of fields.
                b"gama" | b"fiel" if format == Format::Mp4 => {}
                b"colr" => put_box(&mut out, b"colr", |out| {
                    out.extend(color(contents.0, format));
                }),
                kind => put_box(&mut out, kind, |out| out.extend(contents.0)),
            }
        }
        Ok(Entry {
            format: target,
            contents: out,
            table_version: 0,
            units: None,
        })
    }

    fn audio_entry(&self, audio: &AudioInfo, format: Format) -> Result<Entry> {
        if audio.channels == 0 || audio.sample_rate == 0 {
            return Err(Error::InvalidInput("sound without channels or sample rate"));
        }
        let mut entry = match format {
            Format::Mp4 => self.mp4_audio_entry(audio),
            Format::Mov => self.mov_audio_entry(audio),
        }?;
        // Those from a file of the other format have another structure.
        if self.stored.is_none() {
            entry.contents.extend(&self.extensions);
        }
        Ok(entry)
    }

    fn mp4_audio_entry(&self, audio: &AudioInfo) -> Result<Entry> {
        let mut target = self.target_format(Format::Mp4)?;
        let channels = channels(audio)?;
        let rate = audio.sample_rate;
        let mut units = None;
        let mut bits = 16;
        if let (Codec::Pcm, Some(pcm)) = (self.codec, audio.pcm) {
            let is_possible = match pcm.is_float {
                true => matches!(pcm.bits, 32 | 64),
                false => matches!(pcm.bits, 16 | 24 | 32) && pcm.is_signed,
            };
            if !is_possible {
                return Err(Error::Unsupported("this uncompressed audio in MP4"));
            }
            if pcm.is_float {
                target = *b"fpcm";
            }
            bits = pcm.bits as u16;
            units = pcm_units(pcm, audio)?;
        }
        // Only version 1 has room for high rates. Compressed audio has them in
        // the configuration too, so there it is better to stay with version 0.
        let has_long_rate = units.is_some() && rate > 0xffff;
        let mut out = entry_start();
        out.extend([0, u8::from(has_long_rate), 0, 0, 0, 0, 0, 0]);
        put_channels_and_rate(&mut out, channels, bits, 0, rate);
        if has_long_rate {
            put_box(&mut out, b"srat", |out| put_u32s(out, &[0, rate]));
        }
        let config: Option<&[u8; 4]> = match self.codec {
            Codec::Opus => Some(b"dOps"),
            Codec::Flac => Some(b"dfLa"),
            Codec::Alac => Some(b"alac"),
            Codec::Ac3 => Some(b"dac3"),
            Codec::Eac3 => Some(b"dec3"),
            Codec::Dts if self.config.is_some() => Some(b"ddts"),
            _ => None,
        };
        if let Some(kind) = config {
            let config = self.need_config()?;
            put_box(&mut out, kind, |out| out.extend(config));
        } else if let Some(pcm) = audio.pcm.filter(|_| units.is_some()) {
            let is_little = u8::from(!pcm.is_big_endian);
            put_box(&mut out, b"pcmC", |out| {
                out.extend([0, 0, 0, 0, is_little, pcm.bits as u8]);
            });
        } else {
            target = *b"mp4a";
            self.put_esds(&mut out, audio_object_type(self.codec, rate)?, 0x15)?;
        }
        Ok(Entry {
            format: target,
            contents: out,
            table_version: u8::from(has_long_rate),
            units,
        })
    }

    fn mov_audio_entry(&self, audio: &AudioInfo) -> Result<Entry> {
        let mut target = self.target_format(Format::Mov)?;
        let rate = audio.sample_rate;
        let mut out = entry_start();

        if let (Codec::Pcm, Some(pcm)) = (self.codec, audio.pcm) {
            let units = pcm_units(pcm, audio)?;
            let is_simple = audio.channels <= 2 && rate <= 0xffff && !pcm.is_float;
            match (pcm.bits, pcm.is_signed) {
                (8, false) if is_simple => target = *b"raw ",
                (8, true) if is_simple => target = *b"twos",
                (16, true) if is_simple && pcm.is_big_endian => target = *b"twos",
                (16, true) if is_simple => target = *b"sowt",
                _ => {
                    const IS_PACKED: u32 = 8;
                    let mut flags = IS_PACKED;
                    flags |= u32::from(pcm.is_float);
                    flags |= u32::from(pcm.is_big_endian) << 1;
                    flags |= u32::from(pcm.is_signed && !pcm.is_float) << 2;
                    let bytes = units.map_or(0, |units| units.bytes);
                    put_version_2(&mut out, audio, [pcm.bits, flags, bytes, 1]);
                    return Ok(Entry {
                        format: *b"lpcm",
                        contents: out,
                        table_version: 0,
                        units,
                    });
                }
            }
            out.extend([0; 8]);
            put_channels_and_rate(&mut out, channels(audio)?, pcm.bits as u16, 0, rate);
            return Ok(Entry {
                format: target,
                contents: out,
                table_version: 0,
                units,
            });
        }
        if matches!(self.codec, Codec::MuLaw | Codec::ALaw) {
            out.extend([0; 8]);
            put_channels_and_rate(&mut out, channels(audio)?, 16, 0, rate);
            return Ok(Entry {
                format: target,
                contents: out,
                table_version: 0,
                units: Some(Units {
                    frames: 1,
                    bytes: audio.channels,
                }),
            });
        }

        // Points in time per packet, and the box that the decoder needs.
        let is_low_rate = rate <= 24_000;
        let (frames, config): (u32, Option<&[u8; 4]>) = match self.codec {
            Codec::Aac => (1024, None),
            Codec::Mp3 if is_low_rate => (576, None),
            Codec::Mp3 => (1152, None),
            Codec::Ac3 => (1536, Some(b"dac3")),
            Codec::Eac3 => (1536, Some(b"dec3")),
            Codec::Alac => {
                // After version and flags.
                let frames = self.need_config()?.get(4..8).unwrap_or(&[0, 0, 16, 0]);
                let frames = frames
                    .iter()
                    .fold(0, |sum, &byte| sum << 8 | u32::from(byte));
                (frames, Some(b"alac"))
            }
            _ => return Err(Error::Unsupported("this codec in MOV")),
        };
        if rate > 0xffff {
            put_version_2(&mut out, audio, [0, 0, 0, frames]);
        } else {
            const VARIABLE_SIZE: i16 = -2;
            out.extend([0, 1, 0, 0, 0, 0, 0, 0]);
            put_channels_and_rate(&mut out, channels(audio)?, 16, VARIABLE_SIZE, rate);
            put_u32s(&mut out, &[frames, 0, 0, 2]);
        }
        let mut wave = Vec::new();
        if let Some(kind) = config {
            let config = self.need_config()?;
            put_box(&mut wave, kind, |out| out.extend(config));
        } else if self.codec == Codec::Aac {
            put_box(&mut wave, b"mp4a", |out| out.extend([0; 4]));
            let object_type = audio_object_type(self.codec, rate)?;
            self.put_esds(&mut wave, object_type, 0x15)?;
        }
        if !wave.is_empty() {
            put_box(&mut out, b"wave", |out| {
                put_box(out, b"frma", |out| out.extend(target));
                out.extend(wave);
                // The end of the list.
                put_box(out, b"\0\0\0\0", |_| {});
            });
        }
        Ok(Entry {
            format: target,
            contents: out,
            table_version: 0,
            units: None,
        })
    }

    /// Adds an `esds` box: descriptors of ISO/IEC 14496-1.
    fn put_esds(&self, out: &mut Vec<u8>, object_type: u8, stream_type: u8) -> Result<()> {
        let config = match self.codec {
            Codec::Aac | Codec::Vorbis => self.need_config()?,
            _ => self.config().unwrap_or(&[]),
        };
        // Enough for any configuration, and not over what the size can tell.
        if config.len() > 0xff_ffff {
            return Err(Error::InvalidInput("too long a configuration"));
        }
        let mut decoder = vec![object_type, stream_type];
        // The size of the buffer and the bit rates are not known.
        decoder.extend([0; 11]);
        if !config.is_empty() {
            put_descriptor(&mut decoder, 5, config);
        }
        let mut stream = vec![0; 3];
        put_descriptor(&mut stream, 4, &decoder);
        put_descriptor(&mut stream, 6, &[2]);
        put_box(out, b"esds", |out| {
            out.extend([0; 4]);
            put_descriptor(out, 3, &stream);
        });
        Ok(())
    }
}

/// The type for a codec, or why there is none in this format.
fn usual_format(codec: Codec, format: Format) -> Result<[u8; 4]> {
    Ok(*match (codec, format) {
        (Codec::H264, _) => b"avc1",
        (Codec::Hevc, _) => b"hvc1",
        (Codec::Av1, _) => b"av01",
        (Codec::Vp8, _) => b"vp08",
        (Codec::Vp9, _) => b"vp09",
        (Codec::Mpeg4Video, _) => b"mp4v",
        (Codec::Mpeg1Video | Codec::Mpeg2Video | Codec::Jpeg, Format::Mp4) => b"mp4v",
        (Codec::Mpeg1Video, Format::Mov) => b"m1v ",
        (Codec::Mpeg2Video, Format::Mov) => b"m2v1",
        (Codec::Jpeg, Format::Mov) => b"jpeg",
        (Codec::H263, Format::Mp4) => b"s263",
        (Codec::H263, Format::Mov) => b"h263",
        (Codec::ProRes, Format::Mov) => b"apcn",
        (Codec::Aac, _) => b"mp4a",
        (Codec::Mp3, Format::Mp4) => b"mp4a",
        (Codec::Mp3, Format::Mov) => b".mp3",
        (Codec::Ac3, _) => b"ac-3",
        (Codec::Eac3, _) => b"ec-3",
        (Codec::Alac, _) => b"alac",
        (Codec::Dts, Format::Mp4) => b"dtsc",
        (Codec::Opus, Format::Mp4) => b"Opus",
        (Codec::Flac, Format::Mp4) => b"fLaC",
        (Codec::Vorbis, Format::Mp4) => b"mp4a",
        (Codec::Pcm, Format::Mp4) => b"ipcm",
        (Codec::Pcm, Format::Mov) => b"lpcm",
        (Codec::MuLaw, Format::Mov) => b"ulaw",
        (Codec::ALaw, Format::Mov) => b"alaw",
        (_, Format::Mp4) => return Err(Error::Unsupported("this codec in MP4")),
        (_, Format::Mov) => return Err(Error::Unsupported("this codec in MOV")),
    })
}

fn video_object_type(codec: Codec) -> Result<u8> {
    match codec {
        Codec::Mpeg4Video => Ok(0x20),
        Codec::Mpeg2Video => Ok(0x61),
        Codec::Mpeg1Video => Ok(0x6a),
        Codec::Jpeg => Ok(0x6c),
        _ => Err(Error::Unsupported("this codec in MP4")),
    }
}

fn audio_object_type(codec: Codec, sample_rate: u32) -> Result<u8> {
    match codec {
        Codec::Aac => Ok(0x40),
        // The lower rates came with MPEG-2.
        Codec::Mp3 if sample_rate <= 24_000 => Ok(0x69),
        Codec::Mp3 => Ok(0x6b),
        Codec::Dts => Ok(0xa9),
        Codec::Vorbis => Ok(0xdd),
        _ => Err(Error::Unsupported("this codec in MP4")),
    }
}

/// The fields that all descriptions have. The data is in the file itself.
fn entry_start() -> Vec<u8> {
    vec![0, 0, 0, 0, 0, 0, 0, 1]
}

fn channels(audio: &AudioInfo) -> Result<u16> {
    u16::try_from(audio.channels).map_err(|_| Error::Unsupported("so many channels"))
}

fn put_channels_and_rate(out: &mut Vec<u8>, channels: u16, bits: u16, compression: i16, rate: u32) {
    out.extend(channels.to_be_bytes());
    out.extend(bits.to_be_bytes());
    out.extend(compression.to_be_bytes());
    out.extend([0; 2]);
    // With 16 bits after the point. 0 if it does not fit.
    let rate = u16::try_from(rate).unwrap_or(0);
    put_u32s(out, &[u32::from(rate) << 16]);
}

/// The fields of a MOV sound description of version 2, which has room for high
/// rates and many channels. The numbers are bits per sample of a channel, flags,
/// bytes per packet and points in time per packet.
fn put_version_2(out: &mut Vec<u8>, audio: &AudioInfo, numbers: [u32; 4]) {
    out.extend([0, 2, 0, 0, 0, 0, 0, 0]);
    // Fixed values where the older versions have other fields.
    out.extend([0, 3, 0, 16, 0xff, 0xfe, 0, 0]);
    put_u32s(out, &[0x1_0000, 72]);
    out.extend(f64::from(audio.sample_rate).to_be_bytes());
    put_u32s(out, &[audio.channels, 0x7f00_0000]);
    put_u32s(out, &numbers);
}

fn pcm_units(pcm: PcmFormat, audio: &AudioInfo) -> Result<Option<Units>> {
    let is_possible = match pcm.is_float {
        true => matches!(pcm.bits, 32 | 64),
        false => matches!(pcm.bits, 8 | 16 | 24 | 32),
    };
    if !is_possible {
        return Err(Error::Unsupported("this number of bits in audio"));
    }
    let bytes = (pcm.bits / 8).checked_mul(audio.channels);
    let bytes = bytes.ok_or(Error::Unsupported("so many channels"))?;
    Ok(Some(Units { frames: 1, bytes }))
}

/// Converts the contents of a `colr` box. MOV and MP4 have different types for
/// the same numbers, and only the one of MP4 tells about the full range.
fn color(contents: &[u8], format: Format) -> Vec<u8> {
    match (format, contents) {
        (Format::Mp4, [b'n', b'c', b'l', b'c', numbers @ ..]) if numbers.len() >= 6 => {
            [b"nclx", &numbers[..6], &[0]].concat()
        }
        (Format::Mov, [b'n', b'c', b'l', b'x', numbers @ .., range])
            if numbers.len() == 6 && range & 0x80 == 0 =>
        {
            [b"nclc", numbers].concat()
        }
        _ => contents.to_vec(),
    }
}

/// The contents have to be shorter than 2^28 bytes.
fn put_descriptor(out: &mut Vec<u8>, tag: u8, contents: &[u8]) {
    let size = contents.len() as u32;
    out.push(tag);
    out.extend([21, 14, 7].map(|shift| (size >> shift) as u8 & 0x7f | 0x80));
    out.push(size as u8 & 0x7f);
    out.extend(contents);
}
