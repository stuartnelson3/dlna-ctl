//! The one way that this crate reads XML.
//!
//! Every parser uses [`XmlReader`], so the rules for untrusted XML are in one
//! place: no `DOCTYPE`, and no entity except the five that XML predefines.
//!
//! `read_text` and `resolve_reference` come from `src/core/soap.rs` in
//! dlna-rs (MIT OR Apache-2.0), by the same author.

use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

/// Why a document was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XmlError {
    NotUtf8,
    /// A `DOCTYPE` can define entities that grow without limit.
    Doctype,
    /// An entity that XML does not predefine.
    UnknownEntity,
    Malformed,
    /// The document ended too early, or a required element is not there.
    Missing,
}

pub(crate) struct XmlReader<'a> {
    reader: Reader<&'a [u8]>,
}

impl<'a> XmlReader<'a> {
    pub(crate) fn from_bytes(document: &'a [u8]) -> Result<Self, XmlError> {
        std::str::from_utf8(document)
            .map(Self::new)
            .map_err(|_| XmlError::NotUtf8)
    }

    pub(crate) fn new(document: &'a str) -> Self {
        let mut reader = Reader::from_str(document);
        // Report `<a/>` as `<a></a>`, so that no parser needs a case for it.
        reader.config_mut().expand_empty_elements = true;
        Self { reader }
    }

    /// The next event. The end of the document is an error, because each
    /// caller stops at an end tag before it.
    pub(crate) fn next(&mut self) -> Result<Event<'a>, XmlError> {
        match self.reader.read_event() {
            Ok(Event::DocType(_)) => Err(XmlError::Doctype),
            Ok(Event::Eof) => Err(XmlError::Missing),
            Ok(event) => Ok(event),
            Err(_) => Err(XmlError::Malformed),
        }
    }

    /// Passes over the element whose start tag was just read.
    pub(crate) fn skip_element(&mut self) -> Result<(), XmlError> {
        self.read_text().map(drop)
    }

    /// Reads the text of the element whose start tag was just read, up to its
    /// end tag. The text of an element inside it is not included.
    ///
    /// The result has no white space at its ends. Trim only the whole value:
    /// `quick-xml` reports `&amp;` as a separate event, so to trim each part
    /// would turn "Danger Mouse & Black Thought" into "Danger Mouse&Black
    /// Thought".
    pub(crate) fn read_text(&mut self) -> Result<String, XmlError> {
        let mut text = String::new();
        let mut depth = 0_usize;
        loop {
            match self.next()? {
                Event::Start(_) => depth += 1,
                Event::End(_) if depth == 0 => return Ok(text.trim().to_string()),
                Event::End(_) => depth -= 1,
                _ if depth > 0 => {}
                Event::Text(part) => {
                    text.push_str(&part.decode().map_err(|_| XmlError::Malformed)?);
                }
                Event::CData(part) => {
                    text.push_str(&part.decode().map_err(|_| XmlError::Malformed)?);
                }
                Event::GeneralRef(reference) => text.push(resolve_reference(&reference)?),
                _ => {}
            }
        }
    }
}

/// The name of an element without its prefix. A device can choose any prefix.
pub(crate) fn local_name(element: &BytesStart<'_>) -> String {
    String::from_utf8_lossy(element.local_name().as_ref()).into_owned()
}

/// The value of an attribute, with its references resolved. `name` includes the
/// prefix, if there is one.
pub(crate) fn attribute(element: &BytesStart<'_>, name: &str) -> Result<Option<String>, XmlError> {
    // The checks compare each attribute with all others. In a large hostile
    // element, that takes minutes. Without them, the first of two wins.
    for attribute in element.attributes().with_checks(false) {
        let attribute = attribute.map_err(|_| XmlError::Malformed)?;
        if attribute.key.as_ref() == name.as_bytes() {
            return attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map(|value| Some(value.into_owned()))
                .map_err(|_| XmlError::Malformed);
        }
    }
    Ok(None)
}

fn resolve_reference(reference: &BytesRef<'_>) -> Result<char, XmlError> {
    let character = reference
        .resolve_char_ref()
        .map_err(|_| XmlError::Malformed)?;
    if let Some(character) = character {
        return Ok(character);
    }
    match reference
        .decode()
        .map_err(|_| XmlError::Malformed)?
        .as_ref()
    {
        "amp" => Ok('&'),
        "lt" => Ok('<'),
        "gt" => Ok('>'),
        "apos" => Ok('\''),
        "quot" => Ok('"'),
        _ => Err(XmlError::UnknownEntity),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the text of the first element.
    fn text_of(document: &str) -> Result<String, XmlError> {
        let mut reader = XmlReader::from_bytes(document.as_bytes())?;
        while !matches!(reader.next()?, Event::Start(_)) {}
        reader.read_text()
    }

    #[test]
    fn the_space_around_an_entity_stays() {
        assert_eq!(
            text_of("<t> Danger Mouse &amp; Black Thought </t>").unwrap(),
            "Danger Mouse & Black Thought"
        );
    }

    #[test]
    fn predefined_entities_and_character_references_are_resolved() {
        assert_eq!(
            text_of("<t>&amp;&lt;&gt;&apos;&quot;&#233;&#xe9;&#27;</t>").unwrap(),
            "&<>'\"éé\u{1b}"
        );
    }

    #[test]
    fn text_is_resolved_once() {
        // DIDL is XML inside a text value, so it is escaped twice.
        assert_eq!(text_of("<t>&lt;a&gt;&amp;amp;</t>").unwrap(), "<a>&amp;");
    }

    #[test]
    fn cdata_is_text() {
        assert_eq!(
            text_of("<t>a <![CDATA[<b> &amp;]]></t>").unwrap(),
            "a <b> &amp;"
        );
    }

    #[test]
    fn an_element_inside_does_not_end_the_text() {
        assert_eq!(text_of("<t>a<t>b<x/>&amp;</t>c</t>").unwrap(), "ac");
    }

    /// Reads an attribute of the first element.
    fn attribute_of(document: &str, name: &str) -> Result<Option<String>, XmlError> {
        match XmlReader::new(document).next()? {
            Event::Start(element) => attribute(&element, name),
            other => panic!("not an element: {other:?}"),
        }
    }

    #[test]
    fn an_attribute_is_read_with_its_references_resolved() {
        let element = r#"<a id=" x&amp;&#233;&lt;$ " x:id="other" empty='' id="second"/>"#;
        assert_eq!(attribute_of(element, "id"), Ok(Some(" x&é<$ ".into())));
        assert_eq!(attribute_of(element, "empty"), Ok(Some(String::new())));
        assert_eq!(attribute_of(element, "none"), Ok(None));
    }

    #[test]
    fn a_bad_attribute_is_an_error() {
        for element in ["<a id=x/>", "<a id/>", r#"<a id="&unknown;"/>"#] {
            assert_eq!(attribute_of(element, "id"), Err(XmlError::Malformed));
        }
    }

    #[test]
    fn many_attributes_do_not_take_long() {
        // As many as fit in one Browse page. A comparison of each pair would
        // be 10^11 steps.
        let many: String = (0..400_000).map(|n| format!(r#"a{n}="" "#)).collect();
        let started = std::time::Instant::now();
        let last = attribute_of(&format!("<a {many} id=\"x\"/>"), "id");
        assert_eq!(last, Ok(Some("x".into())));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn an_empty_element_is_like_one_with_no_content() {
        assert_eq!(text_of("<t/>").unwrap(), "");
    }

    #[test]
    fn a_doctype_is_refused() {
        for document in [
            r#"<!DOCTYPE t [<!ENTITY a "aaaa"><!ENTITY b "&a;&a;">]><t>&b;</t>"#,
            r#"<!DOCTYPE t SYSTEM "http://192.168.1.1/x"><t/>"#,
            "<!doctype t><t>a</t>",
        ] {
            assert_eq!(text_of(document), Err(XmlError::Doctype));
        }
    }

    #[test]
    fn bad_documents_are_errors() {
        for (document, error) in [
            ("<t>&unknown;</t>", XmlError::UnknownEntity),
            ("<t>&#xD800;</t>", XmlError::Malformed),
            ("<t>&#x110000;</t>", XmlError::Malformed),
            ("<t>a</x>", XmlError::Malformed),
            ("<t>a", XmlError::Missing),
            ("", XmlError::Missing),
        ] {
            assert_eq!(text_of(document), Err(error), "{document}");
        }
        assert_eq!(
            XmlReader::from_bytes(b"<t>\xe9</t>").err(),
            Some(XmlError::NotUtf8)
        );
    }

    #[test]
    fn deep_nesting_is_not_a_problem() {
        let deep = format!(
            "<t>{}{}a</t>",
            "<x>".repeat(200_000),
            "</x>".repeat(200_000)
        );
        assert_eq!(text_of(&deep).unwrap(), "a");
    }
}
