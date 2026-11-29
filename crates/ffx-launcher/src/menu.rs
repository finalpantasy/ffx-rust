//! What the launcher reads from the player's `data/metamenu.vbf`
//! (docs/formats/launcher.md, "Its data"): the menu's layout
//! (`MenuActiveRects.xml`), the dialog's text (`SettingsLoc.xml`), the
//! pictures, the sounds and the staff list (`credit.dat`). Nothing of it
//! is in this repository or our packages.

use std::path::{Path, PathBuf};

/// The folder of the menu's files inside the archive.
pub const MENU: &str = "MetaMenu/PS3Data/MenuMetaMenu/";
/// The folder of the staff roll's pictures.
pub const CREDIT: &str = "MetaMenu/PS3Data/MenuCredit/";
/// The staff list.
pub const CREDIT_DAT: &str = "MetaMenu/GameData/PS3Data/MenuCreditsText/credit.dat";

/// An element of a small XML tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

/// A child: an element or text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Element(Element),
    Text(String),
}

impl Element {
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The child elements.
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    /// The first text child (`XPath`'s `text()`).
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        self.children.iter().find_map(|n| match n {
            Node::Text(t) => Some(t.as_str()),
            Node::Element(_) => None,
        })
    }

    /// All text inside (`InnerText`).
    #[must_use]
    pub fn inner_text(&self) -> String {
        let mut s = String::new();
        for n in &self.children {
            match n {
                Node::Text(t) => s.push_str(t),
                Node::Element(e) => s.push_str(&e.inner_text()),
            }
        }
        s
    }

    /// The first child `name` that meets the launcher's condition
    /// (`Program.XmlNodeSelectorCondition`):
    /// `[(not(@language) or @language='<lang>') and not(@small)]`, the
    /// last part only when the screen is not small.
    #[must_use]
    pub fn select(&self, name: &str, sel: &Selector) -> Option<&Element> {
        self.elements().find(|e| e.name == name && sel.accepts(e))
    }
}

/// The launcher's language and screen size condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub language: String,
    pub small: bool,
}

impl Selector {
    #[must_use]
    pub fn accepts(&self, e: &Element) -> bool {
        e.attr("language").is_none_or(|l| l == self.language)
            && (self.small || e.attr("small").is_none())
    }
}

/// An XML document's root element, or `None` when it is not XML.
#[must_use]
pub fn parse_xml(text: &str) -> Option<Element> {
    use quick_xml::events::{BytesStart, Event};
    fn start(e: &BytesStart) -> Element {
        Element {
            name: String::from_utf8_lossy(e.name().as_ref()).into_owned(),
            attrs: e
                .attributes()
                .flatten()
                .map(|a| {
                    (
                        String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                        a.unescape_value()
                            .map(std::borrow::Cow::into_owned)
                            .unwrap_or_default(),
                    )
                })
                .collect(),
            children: Vec::new(),
        }
    }
    let mut reader = quick_xml::Reader::from_str(text);
    let mut stack: Vec<Element> = vec![Element::default()];
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => stack.push(start(&e)),
            Event::Empty(e) => stack.last_mut()?.children.push(Node::Element(start(&e))),
            Event::End(_) => {
                let done = stack.pop()?;
                stack.last_mut()?.children.push(Node::Element(done));
            }
            Event::Text(t) => {
                let t = t.unescape().ok()?.into_owned();
                // whitespace between elements is not a text node (.NET's
                // default XmlDocument drops it too)
                if !t.trim().is_empty() {
                    stack.last_mut()?.children.push(Node::Text(t));
                }
            }
            Event::CData(t) => {
                let t = String::from_utf8_lossy(&t).into_owned();
                stack.last_mut()?.children.push(Node::Text(t));
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let root = stack.pop()?;
    root.elements().next().cloned()
}

/// A text file of the archive as the launcher reads it
/// (`Program.LoadVBFUTF8Text`): UTF-8 after its first three bytes (the
/// byte order mark every one of them has).
#[must_use]
pub fn utf8_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.get(3..).unwrap_or_default()).into_owned()
}

/// A rectangle in the menu's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// What a menu entry does (`<OnClick>`, a method name of `MainForm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// `OnFFXClicked`: FINAL FANTASY X (`FFX.exe`).
    Ffx,
    /// `OnSideStoryClicked`: Eternal Calm (`FFX.exe _ECalm`).
    EternalCalm,
    /// `OnFFX2Clicked`: FINAL FANTASY X-2 (`FFX-2.exe`).
    Ffx2,
    /// `OnLastMissionClicked`: X-2 Last Mission (`FFX-2.exe FFX2_LASTMISSION`).
    LastMission,
    /// `OnCreditClicked`: `FFX&X-2_Will.exe`.
    Credits,
    /// `OnCredit2014Clicked`: the launcher's own staff roll.
    Credits2014,
    /// `OnConfigClicked`: the SETTING dialog.
    Settings,
}

impl Action {
    #[must_use]
    pub fn from_method(name: &str) -> Option<Self> {
        Some(match name {
            "OnFFXClicked" => Self::Ffx,
            "OnSideStoryClicked" => Self::EternalCalm,
            "OnFFX2Clicked" => Self::Ffx2,
            "OnLastMissionClicked" => Self::LastMission,
            "OnCreditClicked" => Self::Credits,
            "OnCredit2014Clicked" => Self::Credits2014,
            "OnConfigClicked" => Self::Settings,
            _ => return None,
        })
    }
}

/// A menu entry: where it is, its highlighted picture (shown under the
/// mouse) and what it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub rect: Rect,
    pub image: String,
    pub action: Action,
}

/// The menu's layout (`MainForm.InitializeActiveRect`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub width: i32,
    pub height: i32,
    pub background: String,
    pub entries: Vec<Entry>,
}

impl Layout {
    /// `MenuActiveRects.xml` for the selector; picture names relative to
    /// the language's folder. Entries whose method is unknown are left
    /// out.
    #[must_use]
    pub fn parse(root: &Element, sel: &Selector) -> Option<Self> {
        let num = |e: &Element, name: &str| -> Option<i32> {
            e.select(name, sel)?.text()?.trim().parse().ok()
        };
        let bg = root.select("Background", sel)?;
        let mut entries = Vec::new();
        for r in root.elements().filter(|e| e.name == "ActiveRect") {
            let Some(action) = r
                .select("OnClick", sel)
                .and_then(Element::text)
                .and_then(|m| Action::from_method(m.trim()))
            else {
                continue;
            };
            entries.push(Entry {
                rect: Rect {
                    left: num(r, "Left")?,
                    top: num(r, "Top")?,
                    width: num(r, "Width")?,
                    height: num(r, "Height")?,
                },
                image: r.select("Image", sel)?.text()?.trim().to_owned(),
                action,
            });
        }
        Some(Self {
            width: num(bg, "Width")?,
            height: num(bg, "Height")?,
            background: bg.select("Image", sel)?.text()?.trim().to_owned(),
            entries,
        })
    }
}

/// One language's texts of `SettingsLoc.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Texts {
    /// `<Title>`: the menu window's title.
    pub title: Option<String>,
    /// `<ConfigTitle>`: the dialog's title.
    pub config_title: Option<String>,
    /// `<Font>`: the dialog's font family.
    pub font: Option<String>,
    /// `<Text Control="...">`: by control name (`label1`, `button1`, ...).
    pub controls: Vec<(String, String)>,
    /// `<Text Key="...">`: by choice key (`SM_WINDOW`, `VQ_LOW`, ...).
    pub keys: Vec<(String, String)>,
}

impl Texts {
    /// The `<Lang>` the selector picks.
    #[must_use]
    pub fn parse(root: &Element, sel: &Selector) -> Self {
        let Some(lang) = root.select("Lang", sel) else {
            return Self::default();
        };
        let text = |name: &str| {
            lang.elements()
                .find(|e| e.name == name)
                .and_then(Element::text)
                .map(str::to_owned)
        };
        let mut t = Self {
            title: text("Title"),
            config_title: text("ConfigTitle"),
            font: text("Font"),
            ..Self::default()
        };
        for e in lang.elements().filter(|e| e.name == "Text") {
            if let Some(c) = e.attr("Control") {
                t.controls.push((c.to_owned(), e.inner_text()));
            } else if let Some(k) = e.attr("Key") {
                t.keys.push((k.to_owned(), e.inner_text()));
            }
        }
        t
    }

    #[must_use]
    pub fn control(&self, name: &str) -> Option<&str> {
        self.controls
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    #[must_use]
    pub fn key(&self, name: &str) -> Option<&str> {
        self.keys
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The staff list (`StaffBinParser.Load`): rows of columns of text.
///
/// `u16` text base, `u16` row count; per row a `u8` column count and per
/// column an `i32` offset from the base to a text: `u8` bold flag (unused),
/// `u16` length + 1, then the UTF-8 bytes XOR 0x5b. All little-endian.
#[must_use]
pub fn parse_staff(b: &[u8]) -> Option<Vec<Vec<String>>> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?));
    let base = usize::from(u16_at(0)?);
    let rows = u16_at(2)?;
    let mut at = 4;
    let mut out = Vec::with_capacity(usize::from(rows));
    for _ in 0..rows {
        let cols = *b.get(at)?;
        at += 1;
        let mut row = Vec::with_capacity(usize::from(cols));
        for _ in 0..cols {
            let off = i32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?);
            at += 4;
            let t = base.checked_add_signed(isize::try_from(off).ok()?)?;
            let len = usize::from(u16_at(t + 1)?.checked_sub(1)?);
            let bytes: Vec<u8> = b
                .get(t + 3..t + 3 + len)?
                .iter()
                .map(|c| c ^ 0x5b)
                .collect();
            row.push(String::from_utf8_lossy(&bytes).into_owned());
        }
        out.push(row);
    }
    Some(out)
}

/// The player's `metamenu.vbf`: `<game>/data/MetaMenu.vbf`, the names
/// matched without case (the launcher's `data\MetaMenu.vbf`; the file is
/// `metamenu.vbf`).
#[must_use]
pub fn find_archive(game: &Path) -> Option<PathBuf> {
    let data = child_ci(game, "data")?;
    child_ci(&data, "MetaMenu.vbf").filter(|p| p.is_file())
}

/// `dir/name`, matched without case when the exact name is missing.
#[must_use]
pub fn child_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    let exact = dir.join(name);
    if exact.exists() {
        return Some(exact);
    }
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
        .map(|e| e.path())
}

/// The archive and the files read from it.
pub struct Data {
    archive: ffx_vbf::Archive,
}

impl Data {
    /// Opens the game's `metamenu.vbf`.
    ///
    /// # Errors
    /// When it is missing or not an archive.
    pub fn open(game: &Path) -> Result<Self, String> {
        let path = find_archive(game)
            .ok_or_else(|| format!("no data/metamenu.vbf in {}", game.display()))?;
        let archive =
            ffx_vbf::Archive::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { archive })
    }

    /// A file's bytes (`Program.LoadVBFData`), names matched as the game
    /// does (`ffx_vbf::normalize_path`: without case).
    #[must_use]
    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        let e = self.archive.find(path)?;
        self.archive.read(e).ok()
    }

    /// An XML file's root element.
    #[must_use]
    pub fn xml(&self, path: &str) -> Option<Element> {
        parse_xml(&utf8_text(&self.read(path)?))
    }
}

/// A decoded picture: RGBA, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A PNG decoded to 8-bit RGBA.
#[must_use]
pub fn decode_png(bytes: &[u8]) -> Option<Picture> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let px = (info.width * info.height) as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buf
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    (rgba.len() == px * 4).then_some(Picture {
        width: info.width,
        height: info.height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECTS: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<FormConfig>
  <Background>
    <Width small="true">640</Width>
    <Height small="true">360</Height>
    <Width>1280</Width>
    <Height>720</Height>
    <Image small="true">360p/titlemenu.png</Image>
    <Image>titlemenu.png</Image>
  </Background>
  <ActiveRect>
    <Image small="true">360p/btn_FFX.png</Image>
    <Image>btn_FFX.png</Image>
    <Left small="true">67</Left>
    <Top small="true">63</Top>
    <Width small="true">167</Width>
    <Height small="true">30</Height>
    <Left>102</Left>
    <Top>129</Top>
    <Width>334</Width>k
    <Height>60</Height>
    <OnClick>OnFFXClicked</OnClick>
  </ActiveRect>
  <ActiveRect>
    <Image>x.png</Image><Left>1</Left><Top>2</Top><Width>3</Width><Height>4</Height>
    <OnClick>OnSomethingElse</OnClick>
  </ActiveRect>
</FormConfig>"#;

    #[test]
    fn layout_by_screen_size() {
        let root = parse_xml(RECTS).unwrap();
        let big = Layout::parse(
            &root,
            &Selector {
                language: "en".into(),
                small: false,
            },
        )
        .unwrap();
        assert_eq!(
            (big.width, big.height, big.background.as_str()),
            (1280, 720, "titlemenu.png")
        );
        assert_eq!(big.entries.len(), 1);
        assert_eq!(
            big.entries[0].rect,
            Rect {
                left: 102,
                top: 129,
                width: 334,
                height: 60
            }
        );
        assert_eq!(big.entries[0].image, "btn_FFX.png");
        assert_eq!(big.entries[0].action, Action::Ffx);
        // small: the first match in document order, the small one
        let small = Layout::parse(
            &root,
            &Selector {
                language: "en".into(),
                small: true,
            },
        )
        .unwrap();
        assert_eq!((small.width, small.height), (640, 360));
        assert_eq!(
            small.entries[0].rect,
            Rect {
                left: 67,
                top: 63,
                width: 167,
                height: 30
            }
        );
        assert_eq!(small.entries[0].image, "360p/btn_FFX.png");
    }

    #[test]
    fn texts_by_language() {
        let xml = "\u{feff}<?xml version=\"1.0\"?><Localization>\
            <Lang language=\"en\"><Font>MS Shell Dlg</Font><Title>T</Title><ConfigTitle>SETTING</ConfigTitle>\
            <Text Control=\"label1\">Language</Text><Text Key=\"SM_FULLSCREEN\">Full Screen Mode</Text></Lang>\
            <Lang language=\"de\"><Title>D</Title><Text Control=\"label1\">Sprache &amp; Text</Text></Lang>\
            </Localization>";
        let root = parse_xml(&utf8_text(&[b"xyz".as_slice(), xml.as_bytes()].concat())).unwrap();
        let en = Texts::parse(
            &root,
            &Selector {
                language: "en".into(),
                small: false,
            },
        );
        assert_eq!(en.title.as_deref(), Some("T"));
        assert_eq!(en.config_title.as_deref(), Some("SETTING"));
        assert_eq!(en.font.as_deref(), Some("MS Shell Dlg"));
        assert_eq!(en.control("label1"), Some("Language"));
        assert_eq!(en.key("SM_FULLSCREEN"), Some("Full Screen Mode"));
        let de = Texts::parse(
            &root,
            &Selector {
                language: "de".into(),
                small: false,
            },
        );
        assert_eq!(de.control("label1"), Some("Sprache & Text"));
        let none = Texts::parse(
            &root,
            &Selector {
                language: "xx".into(),
                small: false,
            },
        );
        assert_eq!(none, Texts::default());
    }

    #[test]
    fn staff_list() {
        // base 0x20, 3 rows: [a, bc], [], [d]
        let enc = |s: &str| -> Vec<u8> {
            let mut v = vec![1];
            v.extend(u16::try_from(s.len() + 1).unwrap().to_le_bytes());
            v.extend(s.bytes().map(|c| c ^ 0x5b));
            v
        };
        let mut b = vec![0x20, 0, 3, 0, 2];
        b.extend(0i32.to_le_bytes());
        b.extend(4i32.to_le_bytes());
        b.push(0);
        b.push(1);
        b.extend(9i32.to_le_bytes());
        b.resize(0x20, 0);
        b.extend(enc("a"));
        b.extend(enc("bc"));
        b.extend(enc("dé"));
        let rows = parse_staff(&b).unwrap();
        assert_eq!(
            rows,
            vec![
                vec!["a".to_owned(), "bc".to_owned()],
                vec![],
                vec!["dé".to_owned()]
            ]
        );
        assert_eq!(parse_staff(&b[..20]), None);
    }
}
