use crate::error::{Error, Result};
use std::collections::BTreeMap;

pub const NS_DAV: &str = "DAV:";
pub const NS_CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
pub const NS_CALSERVER: &str = "http://calendarserver.org/ns/";
pub const NS_APPLE_ICAL: &str = "http://apple.com/ns/ical/";

const MAX_XML_DEPTH: usize = 32;
const MAX_XML_NODES: usize = 50_000;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct XmlQName {
    pub ns: String,
    pub local: String,
}

impl XmlQName {
    pub fn new(ns: impl Into<String>, local: impl Into<String>) -> Self {
        Self {
            ns: ns.into(),
            local: local.into(),
        }
    }

    pub fn matches(&self, expected_ns: &str, expected_local: &str) -> bool {
        self.ns == expected_ns && self.local.eq_ignore_ascii_case(expected_local)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XmlNode {
    Element(XmlElement),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmlElement {
    pub name: XmlQName,
    pub attributes: BTreeMap<String, String>,
    pub children: Vec<XmlNode>,
}

impl XmlElement {
    pub fn new(ns: impl Into<String>, local: impl Into<String>) -> Self {
        Self {
            name: XmlQName::new(ns, local),
            attributes: BTreeMap::new(),
            children: Vec::new(),
        }
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        let s = text.into();
        if !s.is_empty() {
            self.children.push(XmlNode::Text(s));
        }
        self
    }

    pub fn with_child(mut self, child: XmlElement) -> Self {
        self.children.push(XmlNode::Element(child));
        self
    }

    pub fn with_attr(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.attributes.insert(key.into(), val.into());
        self
    }

    pub fn child(&self, ns: &str, local: &str) -> Option<&XmlElement> {
        self.children.iter().find_map(|node| match node {
            XmlNode::Element(el) if el.name.matches(ns, local) => Some(el),
            _ => None,
        })
    }

    pub fn child_any_ns(&self, local: &str) -> Option<&XmlElement> {
        self.children.iter().find_map(|node| match node {
            XmlNode::Element(el) if el.name.local.eq_ignore_ascii_case(local) => Some(el),
            _ => None,
        })
    }

    pub fn children_matching<'a>(
        &'a self,
        ns: &'a str,
        local: &'a str,
    ) -> impl Iterator<Item = &'a XmlElement> + 'a {
        self.children.iter().filter_map(move |node| match node {
            XmlNode::Element(el) if el.name.matches(ns, local) => Some(el),
            _ => None,
        })
    }

    pub fn descendants<'a>(&'a self, ns: &'a str, local: &'a str) -> Vec<&'a XmlElement> {
        let mut out = Vec::new();
        self.collect_descendants(ns, local, &mut out);
        out
    }

    fn collect_descendants<'a>(&'a self, ns: &str, local: &str, out: &mut Vec<&'a XmlElement>) {
        for node in &self.children {
            if let XmlNode::Element(el) = node {
                if el.name.matches(ns, local) {
                    out.push(el);
                }
                el.collect_descendants(ns, local, out);
            }
        }
    }

    pub fn text_content(&self) -> String {
        let mut out = String::new();
        self.append_text(&mut out);
        out
    }

    fn append_text(&self, buf: &mut String) {
        for node in &self.children {
            match node {
                XmlNode::Text(t) => buf.push_str(t),
                XmlNode::Element(el) => el.append_text(buf),
            }
        }
    }
}

pub fn escape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn escape_xml_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn unescape_xml_entities(input: &str) -> Result<String> {
    if !input.contains('&') {
        return Ok(input.to_owned());
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        let semi = after_amp
            .find(';')
            .ok_or_else(|| Error::invalid("unterminated XML entity reference"))?;
        let entity = &after_amp[..semi];
        match entity {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                let code = u32::from_str_radix(&entity[2..], 16)
                    .map_err(|_| Error::invalid("invalid hex character entity in XML"))?;
                let ch = char::from_u32(code)
                    .ok_or_else(|| Error::invalid("invalid Unicode scalar in XML entity"))?;
                out.push(ch);
            }
            _ if entity.starts_with('#') => {
                let code: u32 = entity[1..]
                    .parse()
                    .map_err(|_| Error::invalid("invalid decimal character entity in XML"))?;
                let ch = char::from_u32(code)
                    .ok_or_else(|| Error::invalid("invalid Unicode scalar in XML entity"))?;
                out.push(ch);
            }
            other => {
                return Err(Error::invalid(format!(
                    "external or unknown XML entity rejected: &{other};"
                )));
            }
        }
        rest = &after_amp[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

struct Frame {
    raw_name: String,
    element: XmlElement,
    ns_scope: BTreeMap<String, String>,
}

/// Safe, zero-XXE namespace-aware WebDAV/CalDAV XML document parser.
pub fn parse_xml_document(input: &str) -> Result<XmlElement> {
    let mut cursor = input.trim_start_matches('\u{feff}').trim();
    if cursor.is_empty() {
        return Err(Error::invalid("empty WebDAV XML payload"));
    }

    let mut stack = Vec::<Frame>::new();
    let mut root: Option<XmlElement> = None;
    let mut node_count = 0usize;

    while !cursor.is_empty() {
        if let Some(lt_pos) = cursor.find('<') {
            if lt_pos > 0 {
                let raw_text = &cursor[..lt_pos];
                if let Some(top) = stack.last_mut() {
                    let decoded = unescape_xml_entities(raw_text)?;
                    if !decoded.trim().is_empty() || !top.element.children.is_empty() {
                        push_merged_text(&mut top.element.children, decoded);
                    }
                } else if !raw_text.trim().is_empty() {
                    return Err(Error::invalid("unexpected text outside XML root element"));
                }
                cursor = &cursor[lt_pos..];
            }

            if cursor.starts_with("<!--") {
                let end = cursor[4..]
                    .find("-->")
                    .ok_or_else(|| Error::invalid("unterminated XML comment"))?;
                cursor = &cursor[4 + end + 3..];
                continue;
            }
            if cursor.starts_with("<![CDATA[") {
                let end = cursor[9..]
                    .find("]]>")
                    .ok_or_else(|| Error::invalid("unterminated XML CDATA section"))?;
                let cdata = &cursor[9..9 + end];
                let top = stack
                    .last_mut()
                    .ok_or_else(|| Error::invalid("CDATA outside XML root element"))?;
                push_merged_text(&mut top.element.children, cdata.to_owned());
                cursor = &cursor[9 + end + 3..];
                continue;
            }
            if cursor.starts_with("<?") {
                let end = cursor[2..]
                    .find("?>")
                    .ok_or_else(|| Error::invalid("unterminated XML processing instruction"))?;
                cursor = &cursor[2 + end + 2..];
                continue;
            }
            if cursor.starts_with("<!") {
                return Err(Error::invalid(
                    "XML DOCTYPE and ENTITY declarations are forbidden for XXE safety",
                ));
            }
            if cursor.starts_with("</") {
                let gt = find_tag_end(&cursor[2..])? + 2;
                let close_name = cursor[2..gt].trim();
                let popped = stack
                    .pop()
                    .ok_or_else(|| Error::invalid("unexpected closing XML tag"))?;
                if popped.raw_name != close_name {
                    return Err(Error::invalid(format!(
                        "mismatched XML tag: opened <{}> but closed </{close_name}>",
                        popped.raw_name
                    )));
                }
                if let Some(parent) = stack.last_mut() {
                    parent.element.children.push(XmlNode::Element(popped.element));
                } else {
                    if root.is_some() {
                        return Err(Error::invalid("multiple XML root elements"));
                    }
                    root = Some(popped.element);
                }
                cursor = &cursor[gt + 1..];
                continue;
            }

            // Opening or self-closing element tag.
            let gt = find_tag_end(&cursor[1..])? + 1;
            let inside = cursor[1..gt].trim();
            let (tag_body, self_closing) = match inside.strip_suffix('/') {
                Some(stripped) => (stripped.trim_end(), true),
                None => (inside, false),
            };
            if tag_body.is_empty() {
                return Err(Error::invalid("empty XML element tag"));
            }

            node_count += 1;
            if node_count > MAX_XML_NODES {
                return Err(Error::invalid("XML node limit exceeded"));
            }
            if stack.len() >= MAX_XML_DEPTH {
                return Err(Error::invalid("XML nesting depth limit exceeded"));
            }

            let (raw_name, raw_attrs) = split_tag_name_and_attrs(tag_body);
            let mut ns_scope = stack
                .last()
                .map(|f| f.ns_scope.clone())
                .unwrap_or_default();
            let parsed_attrs = parse_attributes(raw_attrs)?;
            let mut clean_attrs = BTreeMap::new();

            for (k, v) in parsed_attrs {
                if k == "xmlns" {
                    ns_scope.insert(String::new(), v);
                } else if let Some(prefix) = k.strip_prefix("xmlns:") {
                    ns_scope.insert(prefix.to_owned(), v);
                } else {
                    clean_attrs.insert(k, v);
                }
            }

            let qname = resolve_qname(raw_name, &ns_scope)?;
            let mut elem = XmlElement {
                name: qname,
                attributes: clean_attrs,
                children: Vec::new(),
            };

            if self_closing {
                if let Some(parent) = stack.last_mut() {
                    parent.element.children.push(XmlNode::Element(elem));
                } else {
                    if root.is_some() {
                        return Err(Error::invalid("multiple XML root elements"));
                    }
                    root = Some(elem);
                }
            } else {
                // Trim pure-whitespace indentation before first child when closed later.
                let _ = &mut elem;
                stack.push(Frame {
                    raw_name: raw_name.to_owned(),
                    element: elem,
                    ns_scope,
                });
            }
            cursor = &cursor[gt + 1..];
        } else {
            if !cursor.trim().is_empty() {
                if let Some(top) = stack.last_mut() {
                    push_merged_text(&mut top.element.children, unescape_xml_entities(cursor)?);
                } else {
                    return Err(Error::invalid("trailing non-whitespace text outside XML root"));
                }
            }
            break;
        }
    }

    if !stack.is_empty() {
        return Err(Error::invalid("unclosed XML element tags at end of document"));
    }
    root.ok_or_else(|| Error::invalid("XML document contained no root element"))
}

fn push_merged_text(children: &mut Vec<XmlNode>, text: String) {
    if let Some(XmlNode::Text(prev)) = children.last_mut() {
        prev.push_str(&text);
    } else {
        children.push(XmlNode::Text(text));
    }
}

fn find_tag_end(slice: &str) -> Result<usize> {
    let mut quote: Option<char> = None;
    for (idx, ch) in slice.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Ok(idx),
            _ => {}
        }
    }
    Err(Error::invalid("unterminated XML tag"))
}

fn split_tag_name_and_attrs(tag_body: &str) -> (&str, &str) {
    for (idx, ch) in tag_body.char_indices() {
        if ch.is_ascii_whitespace() {
            return (&tag_body[..idx], tag_body[idx..].trim_start());
        }
    }
    (tag_body, "")
}

fn parse_attributes(mut input: &str) -> Result<Vec<(String, String)>> {
    let mut attrs = Vec::new();
    while !input.is_empty() {
        input = input.trim_start();
        if input.is_empty() {
            break;
        }
        let eq_idx = input
            .find('=')
            .ok_or_else(|| Error::invalid("malformed XML attribute without '='"))?;
        let key = input[..eq_idx].trim();
        if key.is_empty() {
            return Err(Error::invalid("empty XML attribute name"));
        }
        let after_eq = input[eq_idx + 1..].trim_start();
        let mut chars = after_eq.chars();
        let Some(quote) = chars.next().filter(|&c| c == '"' || c == '\'') else {
            return Err(Error::invalid("XML attribute value must be quoted"));
        };
        let rest = &after_eq[quote.len_utf8()..];
        let close_idx = rest
            .find(quote)
            .ok_or_else(|| Error::invalid("unterminated XML attribute quote"))?;
        let decoded = unescape_xml_entities(&rest[..close_idx])?;
        attrs.push((key.to_owned(), decoded));
        input = &rest[close_idx + quote.len_utf8()..];
    }
    Ok(attrs)
}

fn resolve_qname(raw_name: &str, scope: &BTreeMap<String, String>) -> Result<XmlQName> {
    if let Some((prefix, local)) = raw_name.split_once(':') {
        if prefix.is_empty() || local.is_empty() {
            return Err(Error::invalid(format!("invalid XML QName: {raw_name}")));
        }
        let ns = scope
            .get(prefix)
            .cloned()
            .or_else(|| builtin_prefix_ns(prefix).map(str::to_owned))
            .ok_or_else(|| Error::invalid(format!("undeclared XML namespace prefix `{prefix}`")))?;
        Ok(XmlQName::new(ns, local))
    } else {
        let ns = scope.get("").cloned().unwrap_or_default();
        Ok(XmlQName::new(ns, raw_name))
    }
}

fn builtin_prefix_ns(prefix: &str) -> Option<&'static str> {
    match prefix {
        "xml" => Some("http://www.w3.org/XML/1998/namespace"),
        "d" | "D" => Some(NS_DAV),
        "c" | "C" | "cal" => Some(NS_CALDAV),
        "cs" | "CS" => Some(NS_CALSERVER),
        "a" | "A" | "ical" => Some(NS_APPLE_ICAL),
        _ => None,
    }
}

/// Serialize an [`XmlElement`] tree into canonical UTF-8 WebDAV/CalDAV XML with standard
/// namespace prefixes (`D:` for `DAV:`, `C:` for CalDAV, `CS:` for CalendarServer, `A:` for Apple).
pub fn serialize_xml_document(root: &XmlElement) -> String {
    let mut used_ns = std::collections::BTreeSet::<String>::new();
    collect_namespaces(root, &mut used_ns);

    let mut prefix_map = BTreeMap::<String, String>::new();
    prefix_map.insert(NS_DAV.to_owned(), "D".to_owned());
    if used_ns.contains(NS_CALDAV) {
        prefix_map.insert(NS_CALDAV.to_owned(), "C".to_owned());
    }
    if used_ns.contains(NS_CALSERVER) {
        prefix_map.insert(NS_CALSERVER.to_owned(), "CS".to_owned());
    }
    if used_ns.contains(NS_APPLE_ICAL) {
        prefix_map.insert(NS_APPLE_ICAL.to_owned(), "A".to_owned());
    }
    let mut custom_idx = 0usize;
    for ns in &used_ns {
        if !ns.is_empty() && !prefix_map.contains_key(ns) {
            custom_idx += 1;
            prefix_map.insert(ns.clone(), format!("ns{custom_idx}"));
        }
    }

    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    write_element(&mut out, root, &prefix_map, true);
    out
}

fn collect_namespaces(el: &XmlElement, set: &mut std::collections::BTreeSet<String>) {
    if !el.name.ns.is_empty() {
        set.insert(el.name.ns.clone());
    }
    for child in &el.children {
        if let XmlNode::Element(c) = child {
            collect_namespaces(c, set);
        }
    }
}

fn write_element(
    out: &mut String,
    el: &XmlElement,
    prefixes: &BTreeMap<String, String>,
    is_root: bool,
) {
    let tag = match prefixes.get(&el.name.ns) {
        Some(p) => format!("{p}:{}", el.name.local),
        None => el.name.local.clone(),
    };
    out.push('<');
    out.push_str(&tag);
    if is_root {
        for (ns, pfx) in prefixes {
            out.push_str(&format!(" xmlns:{pfx}=\"{}\"", escape_xml_attr(ns)));
        }
    }
    for (k, v) in &el.attributes {
        out.push_str(&format!(" {k}=\"{}\"", escape_xml_attr(v)));
    }
    if el.children.is_empty() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for node in &el.children {
        match node {
            XmlNode::Text(t) => out.push_str(&escape_xml_text(t)),
            XmlNode::Element(child) => write_element(out, child, prefixes, false),
        }
    }
    out.push_str("</");
    out.push_str(&tag);
    out.push('>');
}
