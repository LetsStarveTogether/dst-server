use std::io::BufRead;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use quick_xml::{
    events::{BytesStart, Event},
    name::{Namespace, ResolveResult},
    reader::NsReader,
};

use crate::{MAX_SAVE_BYTES, MapView};

const SVG: Namespace<'_> = Namespace("http://www.w3.org/2000/svg");
const DC: Namespace<'_> = Namespace("http://purl.org/dc/elements/1.1/");
const RDF: Namespace<'_> = Namespace("http://www.w3.org/1999/02/22-rdf-syntax-ns#");
const ID: &str = "dst-map";
const DATA_URI: &str = "data:application/cbor;base64,";

pub(super) fn write(svg: &mut String, map: &MapView) -> Result<()> {
    use std::fmt::Write;
    write!(svg, r#"<metadata id="{ID}">{DATA_URI}"#)?;
    STANDARD.encode_string(map.to_cbor()?, svg);
    svg.push_str("</metadata>");
    Ok(())
}

impl MapView {
    /// Recover the source view from an SVG exported with `embed_map`.
    pub fn from_svg(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_SAVE_BYTES,
            "SVG exceeds the file size limit"
        );
        let mut xml = NsReader::from_reader(bytes);
        let start = child(&mut xml, "metadata", Some(ID)).context("SVG has no embedded map")?;
        let text = xml.read_text(start.name())?;
        let encoded = text
            .trim_ascii()
            .strip_prefix(DATA_URI)
            .context("expected embedded CBOR data URI")?;
        let data = STANDARD
            .decode(encoded)
            .context("invalid base64 in SVG map metadata")?;
        Self::from_cbor(&data)
    }
}

/// Read a direct child of the SVG root, skipping unrelated subtrees.
fn child(
    xml: &mut NsReader<impl BufRead>,
    name: &str,
    id: Option<&str>,
) -> Result<BytesStart<'static>> {
    let mut buf = Vec::new();
    let mut root = false;
    loop {
        buf.clear();
        let (ns, event) = xml.read_resolved_event_into(&mut buf).context("read SVG")?;
        match event {
            Event::Text(text) if !root && !text.trim_ascii().is_empty() => {
                bail!("expected an SVG document");
            }
            Event::Start(tag) if !root => {
                ensure!(
                    ns == ResolveResult::Bound(SVG) && tag.local_name().as_ref() == "svg",
                    "expected an SVG document"
                );
                root = true;
            }
            Event::Start(tag) => {
                if ns == ResolveResult::Bound(SVG) && tag.local_name().as_ref() == name {
                    let matches = match id {
                        None => true,
                        Some(id) => tag.try_get_attribute("id")?.is_some_and(|a| a.value == id),
                    };
                    if matches {
                        return Ok(tag.into_owned());
                    }
                }
                xml.read_to_end_into(tag.name(), &mut Vec::new())?;
            }
            Event::End(_) | Event::Eof => bail!("missing SVG {name}"),
            _ => {}
        }
    }
}

pub(super) fn description(reader: impl BufRead) -> Result<String> {
    let mut xml = NsReader::from_reader(reader);
    let start = child(&mut xml, "desc", None)?;
    let mut buf = Vec::new();
    let text = xml.read_text_into(start.name(), &mut buf)?;
    Ok(quick_xml::escape::unescape(&text)?.into_owned())
}

pub(super) fn xmp(description: &str) -> Vec<u8> {
    let text = quick_xml::escape::partial_escape(description);
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
<rdf:RDF xmlns:rdf="{RDF}">
<rdf:Description rdf:about="" xmlns:dc="{DC}">
<dc:description><rdf:Alt><rdf:li xml:lang="x-default">{text}</rdf:li></rdf:Alt></dc:description>
</rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
    .into_bytes()
}

pub(super) fn xmp_description(bytes: &[u8]) -> Result<String> {
    let mut xml = NsReader::from_reader(bytes);
    let mut in_description = false;
    loop {
        match xml.read_resolved_event()? {
            (ResolveResult::Bound(DC), Event::Start(tag))
                if tag.local_name().as_ref() == "description" =>
            {
                in_description = true;
            }
            (ResolveResult::Bound(RDF), Event::Start(tag))
                if in_description && tag.local_name().as_ref() == "li" =>
            {
                let text = xml.read_text(tag.name())?;
                return Ok(quick_xml::escape::unescape(&text)?.into_owned());
            }
            (ResolveResult::Bound(DC), Event::End(tag))
                if tag.local_name().as_ref() == "description" =>
            {
                break;
            }
            (_, Event::Eof) => break,
            _ => {}
        }
    }
    bail!("WebP has no map description")
}
