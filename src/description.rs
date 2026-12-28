//! `stsd`: how the samples of a track are coded.

use crate::boxes::{Fields, boxes, find, put_box};
use crate::{Error, Format, FourCc, Result};

/// How samples are coded. Most tracks have one description for all of them.
#[derive(Debug, Clone)]
pub struct SampleDescription {
    pub(crate) format: FourCc,
    pub(crate) codec: Codec,
    pub(crate) config: Option<Vec<u8>>,
    pub(crate) media: Media,
    /// The boxes after the fixed fields.
    pub(crate) extensions: Vec<u8>,
    /// `None` if it does not come from a file, or was damaged.
    pub(crate) stored: Option<Stored>,
    pub(crate) is_external: bool,
    pub(crate) units: Option<Units>,
}

/// A description as it is in a file.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub format: Format,
    /// Version of the `stsd` box. The meaning of the fields depends on it.
    pub table_version: u8,
    /// The contents of its box.
    pub entry: Vec<u8>,
}

/// What a decoder is needed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    Vp8,
    Vp9,
    /// MPEG-4 Part 2.
    Mpeg4Video,
    Mpeg2Video,
    Mpeg1Video,
    H263,
    ProRes,
    Jpeg,
    Aac,
    /// MPEG-1 and MPEG-2 audio, usually Layer III.
    Mp3,
    Ac3,
    Eac3,
    Dts,
    Opus,
    Vorbis,
    Flac,
    Alac,
    /// Uncompressed audio. [`AudioInfo::pcm`] has the details.
    Pcm,
    MuLaw,
    ALaw,
    /// Everything else, encrypted tracks too.
    /// [`SampleDescription::format`] tells more.
    Other,
}

/// What the file says about the pictures.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct VideoInfo {
    /// Width in pixels, as stored.
    pub width: u32,
    /// Height in pixels, as stored.
    pub height: u32,
    /// Width and height of a pixel in relation to each other. (1, 1) is square.
    pub pixel_aspect: (u32, u32),
}

/// What the file says about the sound. For compressed sound, the
/// [configuration](SampleDescription::config) of the decoder is more reliable.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AudioInfo {
    /// Number of channels.
    pub channels: u32,
    /// Sample rate in Hz, or 0 if the file does not tell.
    pub sample_rate: u32,
    /// For uncompressed audio.
    pub pcm: Option<PcmFormat>,
}

/// How uncompressed audio is stored. The channels are interleaved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    /// Bits per sample of one channel.
    pub bits: u32,
    /// Floating point instead of integers.
    pub is_float: bool,
    /// Whether integers are signed. Otherwise the middle of the range is
    /// silence.
    pub is_signed: bool,
    /// Whether the most significant byte comes first.
    pub is_big_endian: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum Media {
    Video(VideoInfo),
    Audio(AudioInfo),
    Other,
}

/// The smallest pieces of audio that has a constant rate. Such tracks have a
/// sample in the sense of the file for every point in time, so they are read
/// in larger blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Units {
    /// How many points in time each has.
    pub frames: u32,
    /// Size in bytes, or 0 if only the sample table tells.
    pub bytes: u32,
}

impl SampleDescription {
    /// Reads an `stsd` box. `external` tells which data references go to other
    /// files.
    pub(crate) fn parse_all(
        mut stsd: Fields,
        handler: &[u8; 4],
        external: &[bool],
    ) -> Result<Vec<SampleDescription>> {
        let (version, _) = stsd.version()?;
        stsd.u32()?;
        let entries = boxes(stsd.0);
        let parse = |(format, entry)| Self::parse(format, entry, handler, version, external);
        // Samples refer to them by index, so all have to stay.
        let damaged = |format| SampleDescription {
            format,
            codec: Codec::Other,
            config: None,
            media: Media::Other,
            extensions: Vec::new(),
            stored: None,
            is_external: false,
            units: None,
        };
        Ok(entries
            .map(|entry| parse(entry).unwrap_or_else(|_| damaged(FourCc(entry.0))))
            .collect())
    }

    fn parse(
        format: [u8; 4],
        mut entry: Fields,
        handler: &[u8; 4],
        table_version: u8,
        external: &[bool],
    ) -> Result<SampleDescription> {
        let whole = entry;
        entry.take(6)?;
        let reference = usize::from(entry.u16()?);
        let mut units = None;
        let mut text_style = None;
        let media = match handler {
            b"vide" => {
                entry.take(16)?;
                let (width, height) = (entry.u16()?.into(), entry.u16()?.into());
                entry.take(50)?;
                let aspect = find(entry, &[b"pasp"]);
                let aspect = aspect.and_then(|mut pasp| Some((pasp.u32().ok()?, pasp.u32().ok()?)));
                Media::Video(VideoInfo {
                    width,
                    height,
                    pixel_aspect: aspect.filter(|a| a.0 > 0 && a.1 > 0).unwrap_or((1, 1)),
                })
            }
            b"soun" => {
                let (info, found) = audio(whole, &mut entry, &format, table_version)?;
                units = found;
                Media::Audio(info)
            }
            _ => {
                if format == *b"tx3g" {
                    // Flags, alignment, background, position and default style.
                    // The text is still of use without them.
                    text_style = entry.take(30).ok();
                }
                Media::Other
            }
        };
        let extensions = entry;
        // MOV puts what the decoder needs in another box.
        let extension = |kind: &[u8; 4]| {
            find(extensions, &[kind]).or_else(|| find(extensions, &[b"wave", kind]))
        };
        let esds = extension(b"esds").and_then(|esds| ElementaryStream::parse(esds).ok());
        let codec = codec_of(&format, esds.as_ref());
        let config = match codec {
            Codec::H264 => extension(b"avcC"),
            Codec::Hevc => extension(b"hvcC"),
            Codec::Av1 => extension(b"av1C"),
            Codec::Vp8 | Codec::Vp9 => extension(b"vpcC"),
            Codec::Opus => extension(b"dOps"),
            Codec::Flac => extension(b"dfLa"),
            Codec::Alac => extension(b"alac"),
            Codec::Ac3 => extension(b"dac3"),
            Codec::Eac3 => extension(b"dec3"),
            Codec::Dts => extension(b"ddts"),
            Codec::H263 => extension(b"d263"),
            _ => None,
        };
        let config = config.or(esds.and_then(|esds| esds.config));
        let config = match text_style {
            Some(style) => Some(text_config(style, extensions)),
            None => config.map(|config| config.0.to_vec()),
        };
        Ok(SampleDescription {
            format: FourCc(format),
            codec,
            config,
            media,
            extensions: extensions.0.to_vec(),
            stored: Some(Stored {
                format: Format::Mp4,
                table_version,
                entry: whole.0.to_vec(),
            }),
            is_external: external.get(reference.wrapping_sub(1)) == Some(&true),
            units,
        })
    }

    /// The start of a file tells its format, not the description.
    pub(crate) fn set_format_of_file(&mut self, format: Format) {
        if let Some(stored) = &mut self.stored {
            stored.format = format;
        }
    }

    /// Takes the size of samples from the sample table, where it is more
    /// reliable.
    ///
    /// FFmpeg says that uncompressed audio with 24 bits in an MP4 file has 32.
    pub(crate) fn correct_size(&mut self, sample_size: u32) {
        let single = self.units.as_mut().filter(|units| units.frames == 1);
        if let Some(units) = single.filter(|_| sample_size > 1) {
            units.bytes = sample_size;
        }
        let Media::Audio(audio) = &mut self.media else {
            return;
        };
        if let (b"ipcm", Some(pcm)) = (&self.format.0, &mut audio.pcm) {
            let bytes = sample_size.checked_div(audio.channels).unwrap_or(0);
            if matches!(bytes, 2..=4) && sample_size % audio.channels == 0 {
                pcm.bits = bytes * 8;
                let bits = pcm.bits as u8;
                // For writing it to another file. The bits follow the type, the
                // version and flags, and the byte order.
                let correct = |data: &mut Vec<u8>| {
                    let position = data.windows(4).position(|kind| kind == b"pcmC");
                    if let Some(field) = position.and_then(|at| data.get_mut(at + 9)) {
                        *field = bits;
                    }
                };
                correct(&mut self.extensions);
                if let Some(stored) = &mut self.stored {
                    correct(&mut stored.entry);
                }
            }
        }
    }

    /// The type of this description in the file, for example `avc1`.
    pub fn format(&self) -> FourCc {
        self.format
    }

    /// What the samples are coded with.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// What the decoder needs before the first sample, if there is such data:
    ///
    /// | Codec | Contents |
    /// |---|---|
    /// | H.264, HEVC, AV1, VP8, VP9 | The `avcC`, `hvcC`, `av1C` or `vpcC` box, without the box header |
    /// | AAC | `AudioSpecificConfig` |
    /// | MPEG-4 video, Vorbis | `DecoderSpecificInfo` |
    /// | Opus, FLAC, ALAC | The `dOps`, `dfLa` or `alac` box, without the box header |
    /// | AC-3, E-AC-3, DTS, H.263 | The `dac3`, `dec3`, `ddts` or `d263` box, without the box header |
    /// | Subtitles with the format `tx3g` | How the text looks, see below |
    ///
    /// The [codec](SampleDescription::codec) of `tx3g` is [`Codec::Other`]. Its
    /// configuration has the fields of `TextSampleEntry` in 3GPP TS 26.245, as
    /// they are in the file:
    ///
    /// | Bytes | Contents |
    /// |---|---|
    /// | 0 to 3 | `displayFlags` |
    /// | 4, 5 | Horizontal and vertical justification |
    /// | 6 to 9 | Background color (RGBA) |
    /// | 10 to 17 | Default text box: top, left, bottom, right |
    /// | 18 to 29 | Default style (`StyleRecord`) |
    /// | From 30 | The font table: the `ftab` box, with the box header. Nothing if the file has none |
    pub fn config(&self) -> Option<&[u8]> {
        self.config.as_deref()
    }

    /// More about the pictures of a video track.
    pub fn video(&self) -> Option<&VideoInfo> {
        match &self.media {
            Media::Video(video) => Some(video),
            _ => None,
        }
    }

    /// More about the sound of an audio track.
    pub fn audio(&self) -> Option<&AudioInfo> {
        match &self.media {
            Media::Audio(audio) => Some(audio),
            _ => None,
        }
    }

    /// The contents of any other box in the description, for example `colr`.
    pub fn extension(&self, kind: FourCc) -> Option<&[u8]> {
        find(Fields(&self.extensions), &[&kind.0]).map(|found| found.0)
    }
}

/// The configuration of `tx3g`: the fixed fields and the font table. Other boxes,
/// such as `btrt`, can be before the table in the file.
fn text_config(style: &[u8], extensions: Fields) -> Vec<u8> {
    let mut config = style.to_vec();
    if let Some(fonts) = find(extensions, &[b"ftab"]) {
        put_box(&mut config, b"ftab", |out| out.extend(fonts.0));
    }
    config
}

/// Which codec a sample description is for.
pub(crate) fn codec_of(format: &[u8; 4], esds: Option<&ElementaryStream>) -> Codec {
    match format {
        b"avc1" | b"avc2" | b"avc3" | b"avc4" | b"dva1" | b"dvav" => Codec::H264,
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => Codec::Hevc,
        b"av01" | b"dav1" => Codec::Av1,
        b"vp08" => Codec::Vp8,
        b"vp09" => Codec::Vp9,
        b"mp4v" | b"mp4a" => match esds.map(|esds| esds.object_type) {
            Some(0x20) => Codec::Mpeg4Video,
            Some(0x21) => Codec::H264,
            Some(0x23) => Codec::Hevc,
            Some(0x60..=0x65) => Codec::Mpeg2Video,
            Some(0x6a) => Codec::Mpeg1Video,
            Some(0x6c) => Codec::Jpeg,
            Some(0x40 | 0x66..=0x68) => Codec::Aac,
            Some(0x69 | 0x6b) => Codec::Mp3,
            Some(0xa5) => Codec::Ac3,
            Some(0xa6) => Codec::Eac3,
            Some(0xa9..=0xac) => Codec::Dts,
            Some(0xad) => Codec::Opus,
            Some(0xdd) => Codec::Vorbis,
            Some(_) => Codec::Other,
            None if format == b"mp4a" => Codec::Aac,
            None => Codec::Mpeg4Video,
        },
        b"m2v1" => Codec::Mpeg2Video,
        b"m1v " | b"m1v1" => Codec::Mpeg1Video,
        b"s263" | b"h263" | b"H263" => Codec::H263,
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => Codec::ProRes,
        b"jpeg" | b"mjpa" | b"mjpb" => Codec::Jpeg,
        b".mp3" | b"ms\0\x55" => Codec::Mp3,
        b"ac-3" => Codec::Ac3,
        b"ec-3" => Codec::Eac3,
        b"dtsc" | b"dtsh" | b"dtsl" | b"dtse" => Codec::Dts,
        b"Opus" => Codec::Opus,
        b"fLaC" => Codec::Flac,
        b"alac" => Codec::Alac,
        b"ulaw" => Codec::MuLaw,
        b"alaw" => Codec::ALaw,
        b"raw " | b"NONE" | b"\0\0\0\0" | b"twos" | b"sowt" | b"in24" | b"in32" | b"fl32"
        | b"fl64" | b"lpcm" | b"ipcm" | b"fpcm" => Codec::Pcm,
        _ => Codec::Other,
    }
}

/// Reads the fields of an audio description after the first 8 bytes, and leaves
/// `entry` where the other boxes start. `whole` is the description from its
/// start.
fn audio<'a>(
    whole: Fields<'a>,
    entry: &mut Fields<'a>,
    format: &[u8; 4],
    table_version: u8,
) -> Result<(AudioInfo, Option<Units>)> {
    let version = entry.u16()?;
    entry.take(6)?;
    let mut channels = u32::from(entry.u16()?);
    let mut bits = u32::from(entry.u16()?);
    let compression = entry.u16()? as i16;
    entry.take(2)?;
    let mut sample_rate = entry.u32()? >> 16;
    // Both formats have a version 1, but only in MOV it brings more fields.
    // MP4 uses it along with version 1 of the `stsd` box.
    let mut flags = 0;
    let mut units = Units {
        frames: 1,
        bytes: 0,
    };
    let has_old_table = match (table_version, version) {
        (0, 1) => {
            let samples_per_packet = entry.u32()?;
            entry.u32()?;
            let bytes_per_frame = entry.u32()?;
            entry.u32()?;
            if samples_per_packet > 0 {
                units = Units {
                    frames: samples_per_packet,
                    bytes: bytes_per_frame,
                };
            }
            compression != -2 && samples_per_packet > 1 && bytes_per_frame > 0
        }
        (0, 2) => {
            let size = entry.u32()? as usize;
            let rate = f64::from_bits(entry.u64()?);
            sample_rate = rate.round() as u32;
            channels = entry.u32()?;
            entry.u32()?;
            bits = entry.u32()?;
            flags = entry.u32()?;
            units.bytes = entry.u32()?;
            entry.u32()?;
            // The size includes the box header.
            let start = size.saturating_sub(8).max(64);
            *entry = Fields(whole.0.get(start..).unwrap_or(&[]));
            false
        }
        _ => false,
    };
    if let Some(mut srat) = find(*entry, &[b"srat"]) {
        srat.version()?;
        sample_rate = srat.u32()?;
    }

    let is_little = || {
        let mut enda = find(*entry, &[b"wave", b"enda"]).or_else(|| find(*entry, &[b"enda"]))?;
        enda.u16().ok().map(|value| value == 1)
    };
    let integer = |bits, is_signed, is_big_endian| PcmFormat {
        bits,
        is_float: false,
        is_signed,
        is_big_endian,
    };
    let float = |bits, is_big_endian| PcmFormat {
        bits,
        is_float: true,
        is_signed: true,
        is_big_endian,
    };
    let is_big = || !is_little().unwrap_or(false);
    let pcm = match format {
        b"raw " => Some(integer(bits, false, true)),
        b"NONE" | b"\0\0\0\0" => Some(integer(bits, bits > 8, true)),
        b"twos" => Some(integer(bits, true, true)),
        b"sowt" => Some(integer(bits, true, false)),
        b"in24" => Some(integer(24, true, is_big())),
        b"in32" => Some(integer(32, true, is_big())),
        b"fl32" => Some(float(32, is_big())),
        b"fl64" => Some(float(64, is_big())),
        b"lpcm" => Some(PcmFormat {
            bits,
            is_float: flags & 1 != 0,
            is_big_endian: flags & 2 != 0,
            is_signed: flags & 5 != 0,
        }),
        b"ipcm" | b"fpcm" => {
            let mut config = find(*entry, &[b"pcmC"]).ok_or(Error::Invalid("missing `pcmC`"))?;
            config.version()?;
            let is_big = config.u8()? & 1 == 0;
            let bits = config.u8()?.into();
            Some(match format {
                b"ipcm" => integer(bits, true, is_big),
                _ => float(bits, is_big),
            })
        }
        _ => None,
    };
    if units.bytes == 0 {
        let bits = match format {
            b"ulaw" | b"alaw" => 8,
            _ => pcm.map_or(0, |pcm| pcm.bits),
        };
        units.bytes = bits.div_ceil(8).saturating_mul(channels);
    }
    let is_constant = has_old_table || pcm.is_some() || matches!(format, b"ulaw" | b"alaw");
    let info = AudioInfo {
        channels,
        sample_rate,
        pcm,
    };
    Ok((info, is_constant.then_some(units)))
}

/// `esds`: the descriptors of ISO/IEC 14496-1.
pub(crate) struct ElementaryStream<'a> {
    object_type: u8,
    config: Option<Fields<'a>>,
}

impl<'a> ElementaryStream<'a> {
    fn parse(mut data: Fields<'a>) -> Result<ElementaryStream<'a>> {
        const STREAM: u8 = 3;
        const DECODER: u8 = 4;
        const DECODER_SPECIFIC: u8 = 5;

        data.version()?;
        let (mut tag, mut contents) = descriptor(&mut data)?;
        if tag == STREAM {
            contents.u16()?;
            let flags = contents.u8()?;
            if flags & 0x80 != 0 {
                contents.u16()?;
            }
            if flags & 0x40 != 0 {
                let length = contents.u8()?;
                contents.take(length.into())?;
            }
            if flags & 0x20 != 0 {
                contents.u16()?;
            }
            (tag, contents) = descriptor(&mut contents)?;
        }
        if tag != DECODER {
            return Err(Error::Invalid("`esds`"));
        }
        let object_type = contents.u8()?;
        contents.take(12)?;
        let mut config = None;
        while let Ok((tag, contents)) = descriptor(&mut contents) {
            if tag == DECODER_SPECIFIC {
                config = Some(contents).filter(|config| !config.0.is_empty());
                break;
            }
        }
        Ok(ElementaryStream {
            object_type,
            config,
        })
    }
}

/// Takes the tag and the contents of a descriptor.
fn descriptor<'a>(data: &mut Fields<'a>) -> Result<(u8, Fields<'a>)> {
    let tag = data.u8()?;
    let mut size = 0;
    for _ in 0..4 {
        let byte = data.u8()?;
        size = size << 7 | usize::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            break;
        }
    }
    // Some files give too large sizes.
    let contents = data.take(size.min(data.0.len()))?;
    Ok((tag, Fields(contents)))
}
