//! Reader for the AppStream catalogue the distribution ships
//! (`archlinux-appstream-data`): names, icons, screenshots and categories.
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};

/// A damaged or hostile catalogue must not fill the memory.
const MAX_XML: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "text", rename_all = "snake_case")]
pub enum Block {
    Paragraph(String),
    Item(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Screenshot {
    pub url: String,
    pub caption: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Component {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: Vec<Block>,
    pub package: String,
    pub icon: Option<PathBuf>,
    pub icon_name: Option<String>,
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    pub screenshots: Vec<Screenshot>,
    pub developer: Option<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub desktop_id: Option<String>,
}

pub fn directory() -> PathBuf {
    std::env::var_os("ARCHON_SWCATALOG_DIR")
        .map_or_else(|| "/usr/share/swcatalog".into(), PathBuf::from)
}

pub fn files(directory: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(directory.join("xml"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.to_string_lossy();
            name.ends_with(".xml") || name.ends_with(".xml.gz")
        })
        .collect();
    files.sort();
    files
}

/// Every graphical application of every catalogue file. One unreadable file
/// does not hide the others.
pub fn load(directory: &Path) -> Vec<Component> {
    let mut all = Vec::new();
    for path in files(directory) {
        match read(&path, &directory.join("icons")) {
            Ok(found) => all.extend(found),
            Err(error) => log::warn!("skipping {}: {error:#}", path.display()),
        }
    }
    all
}

fn read(path: &Path, icons: &Path) -> Result<Vec<Component>> {
    let file = File::open(path).context("cannot open catalogue")?;
    let input: Box<dyn Read> = if path.extension().is_some_and(|e| e == "gz") {
        Box::new(flate2::read::MultiGzDecoder::new(file))
    } else {
        Box::new(file)
    };
    parse(
        BufReader::with_capacity(1 << 16, input.take(MAX_XML)),
        icons,
    )
}

fn attribute(tag: &BytesStart, name: &str) -> Option<String> {
    let found = tag.try_get_attribute(name).ok()??;
    Some(found.unescape_value().ok()?.into_owned())
}

/// Runs of spaces and line breaks come from the XML's own indentation.
fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cached_icon(icons: &Path, origin: &str, sizes: &BTreeMap<u32, String>) -> Option<PathBuf> {
    // The catalogue lists the small sizes; the 128 px file has the same name.
    let name = sizes.values().next_back()?;
    if name.contains('/') || origin.contains('/') || origin.starts_with('.') {
        return None;
    }
    [128, 64, 48]
        .iter()
        .map(|size| icons.join(origin).join(format!("{size}x{size}")).join(name))
        .find(|path| path.is_file())
}

pub fn parse(input: impl BufRead, icons: &Path) -> Result<Vec<Component>> {
    let mut reader = Reader::from_reader(input);
    let (mut buffer, mut found) = (Vec::new(), Vec::new());
    let mut origin = String::new();
    let mut path: Vec<String> = Vec::new();
    let mut item: Option<Component> = None;
    let mut sizes = BTreeMap::new();
    let mut text = String::new();
    // Depth of an element in another language: everything below it is skipped.
    let mut foreign: Option<usize> = None;
    let mut kind = String::new();
    let mut shot = Screenshot::default();
    loop {
        match reader.read_event_into(&mut buffer)? {
            Event::Eof => break,
            Event::Start(tag) => {
                let name = String::from_utf8_lossy(tag.local_name().as_ref()).into_owned();
                path.push(name.clone());
                if foreign.is_none()
                    && attribute(&tag, "xml:lang").is_some_and(|l| l != "en" && l != "C")
                {
                    foreign = Some(path.len());
                }
                // Emphasis inside a paragraph belongs to its text.
                if !matches!(name.as_str(), "em" | "code") {
                    text.clear();
                }
                match name.as_str() {
                    "components" => origin = attribute(&tag, "origin").unwrap_or_default(),
                    "component" => {
                        let graphical = attribute(&tag, "type").is_some_and(|t| {
                            matches!(
                                t.as_str(),
                                "desktop-application" | "desktop" | "web-application"
                            )
                        });
                        item = graphical.then(Component::default);
                        sizes.clear();
                    }
                    "screenshot" => shot = Screenshot::default(),
                    "icon" | "url" | "launchable" | "image" => {
                        kind = attribute(&tag, "type").unwrap_or_default();
                        if name == "image" && kind != "thumbnail" {
                            let side =
                                |n| attribute(&tag, n).and_then(|v| v.parse().ok()).unwrap_or(0);
                            (shot.width, shot.height) = (side("width"), side("height"));
                        }
                        if name == "icon" && kind == "cached" {
                            kind =
                                format!("cached {}", attribute(&tag, "width").unwrap_or_default());
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(part) => text.push_str(&part.xml_content()?),
            Event::CData(part) => text.push_str(&part.decode()?),
            Event::GeneralRef(entity) => {
                if let Some(c) = entity.resolve_char_ref()? {
                    text.push(c);
                } else {
                    text.push_str(match entity.as_ref() {
                        b"amp" => "&",
                        b"lt" => "<",
                        b"gt" => ">",
                        b"quot" => "\"",
                        b"apos" => "'",
                        _ => " ",
                    });
                }
            }
            Event::End(tag) => {
                let name = String::from_utf8_lossy(tag.local_name().as_ref()).into_owned();
                let parent = path
                    .len()
                    .checked_sub(2)
                    .map(|i| path[i].clone())
                    .unwrap_or_default();
                if let Some(app) = item.as_mut().filter(|_| foreign.is_none()) {
                    let value = tidy(&text);
                    let some = || Some(value.clone()).filter(|v| !v.is_empty());
                    match (parent.as_str(), name.as_str()) {
                        ("component", "id") => app.id = value,
                        ("component", "name") => app.name = value,
                        ("component", "summary") => app.summary = value,
                        ("component", "pkgname") => app.package = value,
                        ("component", "project_license") => app.license = some(),
                        ("component", "developer_name") | ("developer", "name") => {
                            app.developer = some()
                        }
                        ("component", "launchable") if kind == "desktop-id" => {
                            app.desktop_id = some()
                        }
                        ("component", "url") if kind == "homepage" => {
                            app.homepage = some()
                                .filter(|u| u.starts_with("https://") || u.starts_with("http://"));
                        }
                        ("component", "icon") if kind == "stock" => app.icon_name = some(),
                        ("component", "icon") => {
                            if let Some(size) = kind.strip_prefix("cached ") {
                                sizes.insert(size.parse().unwrap_or(0), value);
                            }
                        }
                        ("categories", "category") => app.categories.extend(some()),
                        ("keywords", "keyword") => app.keywords.extend(some()),
                        ("screenshot", "caption") => shot.caption = value,
                        // Screenshots are fetched later, and only over HTTPS.
                        ("screenshot", "image") if kind != "thumbnail" => shot.url = value,
                        ("screenshots", "screenshot") if shot.url.starts_with("https://") => {
                            app.screenshots.push(std::mem::take(&mut shot));
                        }
                        ("description", "p") => {
                            app.description.extend(some().map(Block::Paragraph))
                        }
                        ("ul" | "ol", "li") => app.description.extend(some().map(Block::Item)),
                        _ => {}
                    }
                }
                if name == "component"
                    && let Some(mut app) = item.take()
                    && !app.id.is_empty()
                    && !app.name.is_empty()
                    && !app.package.is_empty()
                {
                    app.icon = cached_icon(icons, &origin, &sizes);
                    found.push(app);
                }
                if foreign == Some(path.len()) {
                    foreign = None;
                }
                path.pop();
                if !matches!(name.as_str(), "em" | "code") {
                    text.clear();
                }
            }
            _ => {}
        }
        buffer.clear();
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0"?>
<components version="1.0" origin="test-origin">
<component type="desktop-application">
  <id>org.example.Paint</id>
  <name>Paint</name><name xml:lang="fr">Peinture</name>
  <summary>Draw &amp; paint</summary>
  <description>
    <p>First <em>great</em>
       line.</p>
    <p xml:lang="fr">Bonjour</p>
    <ul><li>Brushes</li><li xml:lang="de">Pinsel</li></ul>
  </description>
  <pkgname>paint</pkgname>
  <launchable type="desktop-id">org.example.Paint.desktop</launchable>
  <icon type="cached" width="48" height="48">paint.png</icon>
  <icon type="cached" width="64" height="64">paint.png</icon>
  <icon type="stock">paint</icon>
  <url type="homepage">https://example.org</url><url type="bugtracker">https://bugs.example.org</url>
  <developer id="x"><name>Example</name></developer>
  <categories><category>Graphics</category></categories>
  <screenshots>
    <screenshot type="default"><caption>Main</caption>
      <image type="source" width="800" height="600">https://example.org/a.png</image>
      <image type="thumbnail" width="80" height="60">https://example.org/t.png</image></screenshot>
    <screenshot><image type="source">http://example.org/insecure.png</image></screenshot>
  </screenshots>
</component>
<component type="addon"><id>x</id><name>Addon</name><pkgname>x</pkgname></component>
</components>"#;

    #[test]
    fn reads_an_application_in_english_and_skips_addons() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("test-origin/128x128");
        std::fs::create_dir_all(&big).unwrap();
        std::fs::write(big.join("paint.png"), "").unwrap();
        let apps = parse(XML.as_bytes(), dir.path()).unwrap();
        assert_eq!(apps.len(), 1);
        let app = &apps[0];
        assert_eq!(
            (app.name.as_str(), app.summary.as_str()),
            ("Paint", "Draw & paint")
        );
        assert_eq!(
            app.description,
            [
                Block::Paragraph("First great line.".into()),
                Block::Item("Brushes".into())
            ]
        );
        assert_eq!(app.icon.as_deref(), Some(big.join("paint.png").as_path()));
        assert_eq!(app.homepage.as_deref(), Some("https://example.org"));
        assert_eq!(app.developer.as_deref(), Some("Example"));
        assert_eq!(
            app.screenshots.len(),
            1,
            "an insecure picture is never fetched"
        );
        assert_eq!(app.screenshots[0].url, "https://example.org/a.png");
        assert_eq!(app.screenshots[0].width, 800);
    }

    #[test]
    fn icon_names_cannot_leave_the_icon_directory() {
        let sizes = BTreeMap::from([(64, "../../../etc/passwd".to_string())]);
        assert_eq!(cached_icon(Path::new("/"), "x", &sizes), None);
    }
}
