//! `meta` and `udta`: titles, cover pictures and other tags.

use crate::boxes::{Fields, boxes, find};
use crate::text::{decode, decode_utf16};

/// Names in the file that are longer than this are left out, because many tags
/// can share one.
const MAX_NAME: usize = 255;

/// What a file says about itself: its title, its cover and so on.
///
/// ```no_run
/// use mp4_tracer::{Reader, TagKind};
///
/// # fn main() -> mp4_tracer::Result<()> {
/// let reader = Reader::open(std::fs::File::open("song.m4a")?)?;
/// let metadata = reader.metadata();
/// println!("{:?} by {:?}", metadata.text(TagKind::Title), metadata.text(TagKind::Artist));
/// if let Some(cover) = metadata.cover() {
///     println!("cover: {:?}, {} bytes", cover.format, cover.data.len());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metadata {
    tags: Vec<Tag>,
}

/// One piece of [`Metadata`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Tag {
    /// What it is about.
    pub kind: TagKind,
    /// Its name in the file. This can be four characters such as `©nam`, a name
    /// such as `com.apple.quicktime.title`, or for tags that programs make up,
    /// three parts such as `----:com.apple.iTunes:LABEL`.
    pub name: String,
    /// What it says.
    pub value: TagValue,
}

/// What a [`Tag`] is about. The formats have several names for most of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum TagKind {
    Title,
    Artist,
    AlbumArtist,
    Album,
    Composer,
    Genre,
    /// When it was made or published. Often this is only a year.
    Date,
    /// Number of the track in the album.
    Track,
    Disc,
    Comment,
    Description,
    LongDescription,
    Copyright,
    Lyrics,
    Keywords,
    Director,
    Producer,
    Publisher,
    /// Name of a TV show.
    Show,
    Season,
    Episode,
    /// Where it was recorded, as in ISO 6709: `+27.5916+086.5640+8850/`.
    Location,
    /// Who made the camera.
    Make,
    /// The model of the camera.
    Model,
    /// The program that made the file.
    Encoder,
    Cover,
    /// See [`Tag::name`].
    Other,
}

/// The value of a [`Tag`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum TagValue {
    Text(String),
    Integer(i64),
    Float(f64),
    /// A number and how many there are, which is 0 if unknown. Tracks and discs
    /// have this.
    NumberOf(u16, u16),
    Picture(Picture),
    /// Something else, with its type in the file.
    Data(u32, Vec<u8>),
}

/// A picture in the metadata, such as a cover.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Picture {
    /// How it is coded.
    pub format: PictureFormat,
    /// The contents of a picture file.
    pub data: Vec<u8>,
}

/// How a [`Picture`] is coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum PictureFormat {
    Jpeg,
    Png,
    Bmp,
    Gif,
    Other,
}

/// Names with four characters, in `ilst` or directly in `udta`.
const SHORT_NAMES: [(&[u8; 4], TagKind); 35] = [
    (b"\xa9nam", TagKind::Title),
    (b"\xa9ART", TagKind::Artist),
    (b"aART", TagKind::AlbumArtist),
    (b"\xa9alb", TagKind::Album),
    (b"\xa9wrt", TagKind::Composer),
    (b"\xa9com", TagKind::Composer),
    (b"\xa9gen", TagKind::Genre),
    (b"gnre", TagKind::Genre),
    (b"\xa9day", TagKind::Date),
    (b"trkn", TagKind::Track),
    (b"\xa9trk", TagKind::Track),
    (b"disk", TagKind::Disc),
    (b"\xa9cmt", TagKind::Comment),
    (b"desc", TagKind::Description),
    (b"\xa9des", TagKind::Description),
    (b"ldes", TagKind::LongDescription),
    (b"cprt", TagKind::Copyright),
    (b"\xa9cpy", TagKind::Copyright),
    (b"\xa9lyr", TagKind::Lyrics),
    (b"keyw", TagKind::Keywords),
    (b"\xa9key", TagKind::Keywords),
    (b"\xa9dir", TagKind::Director),
    (b"\xa9prd", TagKind::Producer),
    (b"\xa9pub", TagKind::Publisher),
    (b"tvsh", TagKind::Show),
    (b"tvsn", TagKind::Season),
    (b"tves", TagKind::Episode),
    (b"\xa9xyz", TagKind::Location),
    (b"\xa9mak", TagKind::Make),
    (b"\xa9mod", TagKind::Model),
    (b"\xa9too", TagKind::Encoder),
    (b"\xa9swr", TagKind::Encoder),
    (b"\xa9enc", TagKind::Encoder),
    (b"covr", TagKind::Cover),
    (b"\xa9aut", TagKind::Artist),
];

/// What Apple's names start with. FFmpeg writes some of them without it.
const PREFIX: &str = "com.apple.quicktime.";

/// Names in a `keys` box.
const LONG_NAMES: [(&str, TagKind); 26] = [
    ("title", TagKind::Title),
    ("artist", TagKind::Artist),
    ("author", TagKind::Artist),
    ("album_artist", TagKind::AlbumArtist),
    ("album", TagKind::Album),
    ("composer", TagKind::Composer),
    ("genre", TagKind::Genre),
    ("creationdate", TagKind::Date),
    ("date", TagKind::Date),
    ("year", TagKind::Date),
    ("track", TagKind::Track),
    ("disc", TagKind::Disc),
    ("comment", TagKind::Comment),
    ("description", TagKind::Description),
    ("copyright", TagKind::Copyright),
    ("lyrics", TagKind::Lyrics),
    ("keywords", TagKind::Keywords),
    ("director", TagKind::Director),
    ("producer", TagKind::Producer),
    ("publisher", TagKind::Publisher),
    ("location.ISO6709", TagKind::Location),
    ("make", TagKind::Make),
    ("model", TagKind::Model),
    ("software", TagKind::Encoder),
    ("encoder", TagKind::Encoder),
    ("artwork", TagKind::Cover),
];

/// Numbers in `gnre`, from 1. They are those of ID3v1.
const GENRES: [&str; 80] = [
    "Blues",
    "Classic Rock",
    "Country",
    "Dance",
    "Disco",
    "Funk",
    "Grunge",
    "Hip-Hop",
    "Jazz",
    "Metal",
    "New Age",
    "Oldies",
    "Other",
    "Pop",
    "R&B",
    "Rap",
    "Reggae",
    "Rock",
    "Techno",
    "Industrial",
    "Alternative",
    "Ska",
    "Death Metal",
    "Pranks",
    "Soundtrack",
    "Euro-Techno",
    "Ambient",
    "Trip-Hop",
    "Vocal",
    "Jazz+Funk",
    "Fusion",
    "Trance",
    "Classical",
    "Instrumental",
    "Acid",
    "House",
    "Game",
    "Sound Clip",
    "Gospel",
    "Noise",
    "Alternative Rock",
    "Bass",
    "Soul",
    "Punk",
    "Space",
    "Meditative",
    "Instrumental Pop",
    "Instrumental Rock",
    "Ethnic",
    "Gothic",
    "Darkwave",
    "Techno-Industrial",
    "Electronic",
    "Pop-Folk",
    "Eurodance",
    "Dream",
    "Southern Rock",
    "Comedy",
    "Cult",
    "Gangsta",
    "Top 40",
    "Christian Rap",
    "Pop/Funk",
    "Jungle",
    "Native American",
    "Cabaret",
    "New Wave",
    "Psychedelic",
    "Rave",
    "Showtunes",
    "Trailer",
    "Lo-Fi",
    "Tribal",
    "Acid Punk",
    "Acid Jazz",
    "Polka",
    "Retro",
    "Musical",
    "Rock & Roll",
    "Hard Rock",
];

impl Metadata {
    /// Reads all that a `moov` box has. What is damaged is left out.
    pub(crate) fn parse(moov: Fields) -> Metadata {
        let mut metadata = Metadata::default();
        // Newer files have this one, and older ones may have it as well for
        // programs that do not know it.
        if let Some(meta) = find(moov, &[b"meta"]) {
            metadata.add_meta(meta);
        }
        for (_, udta) in boxes(moov.0).filter(|(kind, _)| kind == b"udta") {
            for (kind, contents) in boxes(udta.0) {
                match kind {
                    [b'm', b'e', b't', b'a'] => metadata.add_meta(contents),
                    [0xa9, ..] => metadata.add_user_data(kind, contents),
                    _ => {}
                }
            }
        }
        metadata
    }

    /// All tags, in the order of the file. There can be several of the same kind,
    /// for example for several artists.
    pub fn tags(&self) -> &[Tag] {
        &self.tags
    }

    /// The first text of a kind.
    pub fn text(&self, kind: TagKind) -> Option<&str> {
        self.of_kind(kind).find_map(|tag| match &tag.value {
            TagValue::Text(text) => Some(text.as_str()),
            _ => None,
        })
    }

    /// The first number of a kind, for example of the track, disc or episode.
    /// This also takes the first part of a text such as `3/12`.
    pub fn number(&self, kind: TagKind) -> Option<i64> {
        self.of_kind(kind).find_map(|tag| match &tag.value {
            TagValue::Integer(number) => Some(*number),
            TagValue::NumberOf(number, _) => Some((*number).into()),
            TagValue::Text(text) => text.split('/').next()?.trim().parse().ok(),
            _ => None,
        })
    }

    /// The first cover.
    pub fn cover(&self) -> Option<&Picture> {
        self.of_kind(TagKind::Cover)
            .find_map(|tag| match &tag.value {
                TagValue::Picture(picture) => Some(picture),
                _ => None,
            })
    }

    fn of_kind(&self, kind: TagKind) -> impl Iterator<Item = &Tag> {
        self.tags.iter().filter(move |tag| tag.kind == kind)
    }

    /// Reads a `meta` box, with short names or with a list of long ones.
    fn add_meta(&mut self, mut meta: Fields) {
        // In MP4 it has a version, in MOV it does not.
        if meta.0.get(4..8) != Some(b"hdlr") && meta.version().is_err() {
            return;
        }
        let names = find(meta, &[b"keys"]).map(names).unwrap_or_default();
        let Some(ilst) = find(meta, &[b"ilst"]) else {
            return;
        };
        for (kind, item) in boxes(ilst.0) {
            let index = u32::from_be_bytes(kind).wrapping_sub(1);
            let name = names.get(usize::try_from(index).unwrap_or(usize::MAX));
            let (tag_kind, name) = match name {
                Some(Some(name)) => (long_kind(name), name.clone()),
                Some(None) => continue,
                None if &kind == b"----" => match own_name(item) {
                    Some(name) => (TagKind::Other, name),
                    None => continue,
                },
                None => (short_kind(&kind), latin1(&kind)),
            };
            for (_, data) in boxes(item.0).filter(|(kind, _)| kind == b"data") {
                if let Some(value) = value(&kind, tag_kind, data) {
                    self.add(tag_kind, &name, value);
                }
            }
        }
    }

    /// Reads a box in `udta` that has text in one or more languages.
    fn add_user_data(&mut self, kind: [u8; 4], mut contents: Fields) {
        while let Ok(size) = contents.u16() {
            // The language does not tell the encoding reliably.
            let text = contents.u16().and_then(|_| contents.take(size.into()));
            let Ok(text) = text else {
                return;
            };
            let value = TagValue::Text(decode(text));
            self.add(short_kind(&kind), &latin1(&kind), value);
        }
    }

    fn add(&mut self, kind: TagKind, name: &str, value: TagValue) {
        self.tags.push(Tag {
            kind,
            name: name.to_string(),
            value,
        });
    }
}

fn short_kind(name: &[u8; 4]) -> TagKind {
    let known = SHORT_NAMES.iter().find(|known| known.0 == name);
    known.map_or(TagKind::Other, |known| known.1)
}

fn long_kind(name: &str) -> TagKind {
    let name = name.strip_prefix(PREFIX).unwrap_or(name);
    let known = LONG_NAMES.iter().find(|known| known.0 == name);
    known.map_or(TagKind::Other, |known| known.1)
}

fn latin1(name: &[u8]) -> String {
    name.iter().map(|&byte| char::from(byte)).collect()
}

/// Reads a `keys` box. Names that are too long are `None`.
fn names(mut keys: Fields) -> Vec<Option<String>> {
    let mut names = Vec::new();
    // Version and count.
    if keys.take(8).is_err() {
        return names;
    }
    // Each has a size and a type like a box.
    for (_, name) in boxes(keys.0) {
        let name = Some(name.0).filter(|name| name.len() <= MAX_NAME);
        names.push(name.map(|name| String::from_utf8_lossy(name).into_owned()));
    }
    names
}

/// The name of a `----` box, from who made it up and what it is.
fn own_name(item: Fields) -> Option<String> {
    let part = |kind| {
        let text = find(item, &[kind])?.0.get(4..)?;
        let is_short = text.len() <= MAX_NAME;
        is_short.then(|| String::from_utf8_lossy(text))
    };
    let mean = part(b"mean").unwrap_or_default();
    Some(format!("----:{mean}:{}", part(b"name")?))
}

/// Reads a `data` box.
fn value(name: &[u8; 4], kind: TagKind, mut data: Fields) -> Option<TagValue> {
    let data_type = data.u32().ok()?;
    let _locale = data.u32().ok()?;
    let data = data.0;
    if kind == TagKind::Cover {
        let format = picture_format(data, data_type);
        // Some programs leave an empty one behind.
        return (!data.is_empty()).then(|| {
            TagValue::Picture(Picture {
                format,
                data: data.to_vec(),
            })
        });
    }
    let word = |index: usize| {
        let bytes = data.get(2 * index..2 * index + 2)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    };
    if name == b"gnre" {
        let index = usize::from(word(0)?).checked_sub(1)?;
        return GENRES.get(index).map(|name| TagValue::Text((*name).into()));
    }
    if matches!(name, b"trkn" | b"disk") {
        return Some(TagValue::NumberOf(word(1)?, word(2).unwrap_or(0)));
    }
    let is_signed = matches!(data_type, 21 | 65 | 66 | 67 | 74);
    let is_unsigned = matches!(data_type, 22 | 75 | 76 | 77 | 78);
    Some(match data_type {
        1 => TagValue::Text(decode(data)),
        2 => TagValue::Text(decode_utf16(data, u16::from_be_bytes)),
        13 | 14 | 27 => TagValue::Picture(Picture {
            format: picture_format(data, data_type),
            data: data.to_vec(),
        }),
        _ if (is_signed || is_unsigned) && (1..=8).contains(&data.len()) => {
            let is_negative = is_signed && data[0] >= 0x80;
            let start = if is_negative { -1 } else { 0 };
            let number = data
                .iter()
                .fold(start, |number: i64, &byte| number << 8 | i64::from(byte));
            TagValue::Integer(number)
        }
        23 => TagValue::Float(f32::from_be_bytes(data.try_into().ok()?).into()),
        24 => TagValue::Float(f64::from_be_bytes(data.try_into().ok()?)),
        _ => TagValue::Data(data_type, data.to_vec()),
    })
}

/// Looks at the picture first, because the type in the file is often wrong.
fn picture_format(data: &[u8], data_type: u32) -> PictureFormat {
    match data {
        [0xff, 0xd8, 0xff, ..] => PictureFormat::Jpeg,
        [0x89, b'P', b'N', b'G', ..] => PictureFormat::Png,
        [b'G', b'I', b'F', b'8', ..] => PictureFormat::Gif,
        [b'B', b'M', ..] => PictureFormat::Bmp,
        _ => match data_type {
            13 => PictureFormat::Jpeg,
            14 => PictureFormat::Png,
            27 => PictureFormat::Bmp,
            _ => PictureFormat::Other,
        },
    }
}
