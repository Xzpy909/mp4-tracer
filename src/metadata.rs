//! `meta` and `udta`: titles, cover pictures and other tags.

use std::collections::HashMap;

use crate::Format;
use crate::boxes::{Fields, boxes, find, put_box, put_u32s};
use crate::text::{cut, decode, decode_utf16};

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

impl Picture {
    /// Finds out the format from the start of a picture file.
    pub fn new(data: Vec<u8>) -> Picture {
        let format = picture_format(&data, 0);
        Picture { format, data }
    }
}

impl From<&str> for TagValue {
    fn from(text: &str) -> TagValue {
        TagValue::Text(text.to_string())
    }
}

impl From<String> for TagValue {
    fn from(text: String) -> TagValue {
        TagValue::Text(text)
    }
}

impl From<i64> for TagValue {
    fn from(number: i64) -> TagValue {
        TagValue::Integer(number)
    }
}

impl From<Picture> for TagValue {
    fn from(picture: Picture) -> TagValue {
        TagValue::Picture(picture)
    }
}

/// Names with four characters, in `ilst` or directly in `udta`.
/// The first one of a kind is for new files.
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

/// What the names of tags that programs make up start with.
const OWN_NAME: &[u8] = b"----:";

/// What Apple's names start with. FFmpeg writes some of them without it.
const PREFIX: &str = "com.apple.quicktime.";

/// Names in a `keys` box. The first one of a kind is for new files.
const LONG_NAMES: [(&str, TagKind); 30] = [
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
    ("synopsis", TagKind::LongDescription),
    ("show", TagKind::Show),
    ("season_number", TagKind::Season),
    ("episode_sort", TagKind::Episode),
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

    /// Has no tags yet.
    pub fn new() -> Metadata {
        Metadata::default()
    }

    /// Adds a tag, with a name that fits the format of the file. For
    /// [`TagKind::Other`] use [`Metadata::add_other`].
    ///
    /// ```
    /// use mp4_tracer::{Metadata, TagKind, TagValue};
    ///
    /// let mut metadata = Metadata::new();
    /// metadata.add(TagKind::Title, "Moonforge");
    /// metadata.add(TagKind::Track, TagValue::NumberOf(3, 12));
    /// ```
    pub fn add(&mut self, kind: TagKind, value: impl Into<TagValue>) {
        self.push(kind, "", value.into());
    }

    /// Adds a tag of another kind, with a name as in [`Tag::name`].
    pub fn add_other(&mut self, name: &str, value: impl Into<TagValue>) {
        self.push(TagKind::Other, name, value.into());
    }

    /// Removes all tags of a kind.
    pub fn remove(&mut self, kind: TagKind) {
        self.tags.retain(|tag| tag.kind != kind);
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
                    self.push(tag_kind, &name, value);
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
            let kind_of_tag = short_kind(&kind);
            // Files can have the same in the new way too.
            let is_there = |tag: &Tag| tag.kind == kind_of_tag && tag.value == value;
            if kind_of_tag == TagKind::Other || !self.tags.iter().any(is_there) {
                self.push(kind_of_tag, &latin1(&kind), value);
            }
        }
    }

    fn push(&mut self, kind: TagKind, name: &str, value: TagValue) {
        self.tags.push(Tag {
            kind,
            name: name.to_string(),
            value,
        });
    }
}

/// Tags that go together under one name.
type Group = (Vec<u8>, Vec<TagValue>);

/// Puts tags with the same name together, and leaves out what is there twice.
fn group(tags: &[Tag], rename: impl Fn(&Tag) -> (Vec<u8>, TagValue)) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut places = HashMap::new();
    for tag in tags {
        let (name, value) = rename(tag);
        let place = *places.entry(name.clone()).or_insert(groups.len());
        match groups.get_mut(place) {
            // This stays fast even if a damaged file has a great many.
            Some((_, values)) if values.iter().take(50).any(|other| *other == value) => {}
            Some((_, values)) => values.push(value),
            None => groups.push((name, vec![value])),
        }
    }
    groups
}

/// Adds the metadata to the contents of `moov`. `udta` is what else there is for
/// the box of this name.
pub(crate) fn put_metadata(out: &mut Vec<u8>, format: Format, metadata: &Metadata, udta: &[u8]) {
    let tags = &metadata.tags;
    let mut udta = udta.to_vec();
    match format {
        Format::Mp4 if !tags.is_empty() => put_box(&mut udta, b"meta", |out| {
            put_u32s(out, &[0]);
            put_box(out, b"hdlr", |out| {
                out.extend(b"\0\0\0\0\0\0\0\0mdirappl\0\0\0\0\0\0\0\0\0");
            });
            put_box(out, b"ilst", |out| {
                for (name, values) in group(tags, for_mp4) {
                    put_short(out, &name, &values);
                }
            });
        }),
        Format::Mp4 => {}
        Format::Mov => {
            // Many programs only know the old way, which is only for text that is
            // not too long.
            let texts = tags.iter().filter(|tag| {
                let is_text = matches!(&tag.value, TagValue::Text(text) if text.len() <= 0xffff);
                is_text && old_name(tag.kind).is_some()
            });
            let texts: Vec<Tag> = texts.cloned().collect();
            let rename = |tag: &Tag| {
                let name = old_name(tag.kind).unwrap_or(b"\xa9inf");
                (name.to_vec(), tag.value.clone())
            };
            for (name, values) in group(&texts, rename) {
                put_box(&mut udta, &four(&name), |out| {
                    for value in &values {
                        let TagValue::Text(text) = value else {
                            continue;
                        };
                        out.extend((text.len() as u16).to_be_bytes());
                        // An unknown language, so that it is UTF-8.
                        out.extend(0x55c4u16.to_be_bytes());
                        out.extend(text.bytes());
                    }
                });
            }
            if !tags.is_empty() {
                put_box(out, b"meta", |out| put_long(out, &group(tags, for_mov)));
            }
        }
    }
    if !udta.is_empty() {
        put_box(out, b"udta", |out| out.extend(udta));
    }
}

/// Adds the contents of a `meta` box with long names.
fn put_long(out: &mut Vec<u8>, groups: &[Group]) {
    put_box(out, b"hdlr", |out| {
        out.extend([0; 8]);
        out.extend(b"mdta");
        out.extend([0; 13]);
    });
    put_box(out, b"keys", |out| {
        put_u32s(out, &[0, groups.len() as u32]);
        for (name, _) in groups {
            put_box(out, b"mdta", |out| out.extend(name));
        }
    });
    put_box(out, b"ilst", |out| {
        for (number, (_, values)) in (1u32..).zip(groups) {
            put_box(out, &number.to_be_bytes(), |out| {
                values.iter().for_each(|value| put_value(out, b"", value));
            });
        }
    });
}

/// Adds a tag with a name of four characters, or one that a program made up.
fn put_short(out: &mut Vec<u8>, name: &[u8], values: &[TagValue]) {
    if name.len() == 4 {
        put_box(out, &four(name), |out| {
            values.iter().for_each(|value| put_value(out, name, value));
        });
        return;
    }
    let own = name.strip_prefix(OWN_NAME).unwrap_or(name);
    let mut parts = own.splitn(2, |&byte| byte == b':');
    let (mean, name) = match (name.len() > own.len(), parts.next(), parts.next()) {
        (true, Some(mean), Some(name)) => (mean, name),
        _ => (&b"com.apple.iTunes"[..], own),
    };
    put_box(out, b"----", |out| {
        for (kind, text) in [(b"mean", mean), (b"name", name)] {
            put_box(out, kind, |out| {
                put_u32s(out, &[0]);
                out.extend(text);
            });
        }
        values.iter().for_each(|value| put_value(out, b"", value));
    });
}

/// Adds a `data` box.
fn put_value(out: &mut Vec<u8>, name: &[u8], value: &TagValue) {
    put_box(out, b"data", |out| {
        let mut put = |data_type: u32, data: &[u8]| {
            put_u32s(out, &[data_type, 0]);
            out.extend(data);
        };
        match value {
            TagValue::Text(text) => put(1, text.as_bytes()),
            TagValue::Integer(number) => {
                let smallest = [1, 2, 4].into_iter().find(|&size| {
                    let limit = 1i64 << (8 * size - 1);
                    (-limit..limit).contains(number)
                });
                // Some programs want these to have a certain size.
                let usual = match name {
                    b"tmpo" => 2,
                    b"tvsn" | b"tves" => 4,
                    _ => 1,
                };
                let size = smallest.unwrap_or(8).max(usual);
                put(21, &number.to_be_bytes()[8 - size..]);
            }
            TagValue::Float(number) => match *number as f32 {
                short if f64::from(short) == *number => put(23, &short.to_be_bytes()),
                _ => put(24, &number.to_be_bytes()),
            },
            TagValue::NumberOf(number, count) => {
                let [a, b] = number.to_be_bytes();
                let [c, d] = count.to_be_bytes();
                let size = if name == b"trkn" { 8 } else { 6 };
                put(0, &[0, 0, a, b, c, d, 0, 0][..size]);
            }
            TagValue::Picture(picture) => {
                let data_type = match picture.format {
                    PictureFormat::Gif => 12,
                    PictureFormat::Jpeg => 13,
                    PictureFormat::Png => 14,
                    PictureFormat::Bmp => 27,
                    PictureFormat::Other => 0,
                };
                put(data_type, &picture.data);
            }
            TagValue::Data(data_type, data) => put(*data_type, data),
        }
    });
}

/// Name and value for a new MP4 file.
fn for_mp4(tag: &Tag) -> (Vec<u8>, TagValue) {
    let mut value = tag.value.clone();
    let known = SHORT_NAMES.iter().find(|known| known.1 == tag.kind);
    let name = match known {
        Some((name, _)) => name.to_vec(),
        None => {
            let short: Option<Vec<u8>> = tag.name.chars().map(|c| u8::try_from(c).ok()).collect();
            let short = short.filter(|name| name.len() == 4 && name != b"----");
            let mut name = short.unwrap_or_else(|| cut(&tag.name, 2 * MAX_NAME).into());
            if known_short(&name) {
                // This would become something else.
                name.splice(..0, *b"----:com.apple.iTunes:");
            }
            name
        }
    };
    match (tag.kind, &tag.value) {
        (TagKind::Track | TagKind::Disc, _) => match number_of(&tag.value) {
            Some((number, count)) => value = TagValue::NumberOf(number, count),
            None => return ([OWN_NAME, b"com.apple.iTunes:", &name].concat(), value),
        },
        (TagKind::Season | TagKind::Episode, TagValue::Text(text)) => {
            if let Ok(number) = text.trim().parse() {
                value = TagValue::Integer(number);
            }
        }
        (_, TagValue::NumberOf(number, count)) => {
            value = TagValue::Text(format!("{number}/{count}"));
        }
        _ => {}
    }
    (name, value)
}

/// Name and value for a new MOV file.
fn for_mov(tag: &Tag) -> (Vec<u8>, TagValue) {
    let value = match &tag.value {
        TagValue::NumberOf(number, 0) => TagValue::Text(number.to_string()),
        TagValue::NumberOf(number, count) => TagValue::Text(format!("{number}/{count}")),
        value => value.clone(),
    };
    let known = LONG_NAMES.iter().find(|known| known.1 == tag.kind);
    let name = match (tag.kind, known) {
        // Apple has no names for these. FFmpeg uses the same ones.
        (TagKind::AlbumArtist | TagKind::Track | TagKind::Disc | TagKind::Lyrics, Some(known)) => {
            known.0.to_string()
        }
        (TagKind::LongDescription, _) => "synopsis".to_string(),
        (TagKind::Show, _) => "show".to_string(),
        (TagKind::Season, _) => "season_number".to_string(),
        (TagKind::Episode, _) => "episode_sort".to_string(),
        (TagKind::Date, _) => match &tag.value {
            TagValue::Text(text) if text.len() > 4 => format!("{PREFIX}creationdate"),
            _ => format!("{PREFIX}year"),
        },
        (_, Some(known)) => format!("{PREFIX}{}", known.0),
        (_, None) => cut(&tag.name, MAX_NAME).to_string(),
    };
    (name.into_bytes(), value)
}

/// The name of a kind in `udta` of a MOV file.
fn old_name(kind: TagKind) -> Option<&'static [u8; 4]> {
    let mut names = SHORT_NAMES.iter();
    let known = names.find(|known| known.1 == kind && known.0[0] == 0xa9)?;
    match kind {
        // The program that made it has another name here.
        TagKind::Encoder => Some(b"\xa9swr"),
        _ => Some(known.0),
    }
}

/// Reads for example `3/12`.
fn number_of(value: &TagValue) -> Option<(u16, u16)> {
    match value {
        TagValue::NumberOf(number, count) => Some((*number, *count)),
        TagValue::Integer(number) => Some((u16::try_from(*number).ok()?, 0)),
        TagValue::Text(text) => {
            let (number, count) = text.split_once('/').unwrap_or((text, "0"));
            Some((number.trim().parse().ok()?, count.trim().parse().ok()?))
        }
        _ => None,
    }
}

fn known_short(name: &[u8]) -> bool {
    SHORT_NAMES.iter().any(|known| known.0 == name)
}

/// Takes a name that is known to have four characters.
fn four(name: &[u8]) -> [u8; 4] {
    name.try_into().unwrap_or(*b"----")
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
