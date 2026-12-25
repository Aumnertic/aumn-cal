use super::xml::{
    NS_APPLE_ICAL, NS_CALDAV, NS_CALSERVER, NS_DAV, XmlElement, parse_xml_document,
    serialize_xml_document,
};
use crate::{
    error::{Error, Result},
    time,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum DavDepth {
    Zero,
    One,
}

impl DavDepth {
    pub fn header_value(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DavRequestSpec {
    pub method: &'static str,
    pub path_or_url: String,
    pub depth: Option<DavDepth>,
    pub content_type: &'static str,
    pub if_match: Option<String>,
    pub if_none_match_star: bool,
    pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DavPrivileges {
    pub can_read: bool,
    pub can_write: bool,
    pub can_write_content: bool,
    pub can_unbind: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DavResponseItem {
    pub href: String,
    pub status_code: u16,
    pub display_name: Option<String>,
    pub current_user_principal: Option<String>,
    pub calendar_home_set: Option<String>,
    pub schedule_inbox_url: Option<String>,
    pub schedule_outbox_url: Option<String>,
    pub etag: Option<String>,
    pub ctag: Option<String>,
    pub sync_token: Option<String>,
    pub calendar_color: Option<String>,
    pub calendar_description: Option<String>,
    pub calendar_timezone: Option<String>,
    pub calendar_data: Option<String>,
    pub is_collection: bool,
    pub is_calendar: bool,
    pub supported_components: Vec<String>,
    pub privileges: DavPrivileges,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiStatusDocument {
    pub responses: Vec<DavResponseItem>,
    pub sync_token: Option<String>,
}

/// Build an RFC 5397 `PROPFIND` request (`Depth: 0`) to discover `current-user-principal`.
pub fn build_principal_discovery_propfind(entry_url: impl Into<String>) -> DavRequestSpec {
    let prop = XmlElement::new(NS_DAV, "prop")
        .with_child(XmlElement::new(NS_DAV, "current-user-principal"))
        .with_child(XmlElement::new(NS_DAV, "displayname"));
    let root = XmlElement::new(NS_DAV, "propfind").with_child(prop);
    DavRequestSpec {
        method: "PROPFIND",
        path_or_url: entry_url.into(),
        depth: Some(DavDepth::Zero),
        content_type: "application/xml; charset=utf-8",
        if_match: None,
        if_none_match_star: false,
        body: serialize_xml_document(&root),
    }
}

/// Build an RFC 4791 + RFC 6638 `PROPFIND` (`Depth: 0`) on the principal URL to discover
/// `calendar-home-set`, `schedule-inbox-URL`, and `schedule-outbox-URL`.
pub fn build_calendar_home_propfind(principal_url: impl Into<String>) -> DavRequestSpec {
    let prop = XmlElement::new(NS_DAV, "prop")
        .with_child(XmlElement::new(NS_CALDAV, "calendar-home-set"))
        .with_child(XmlElement::new(NS_CALDAV, "schedule-inbox-URL"))
        .with_child(XmlElement::new(NS_CALDAV, "schedule-outbox-URL"))
        .with_child(XmlElement::new(NS_DAV, "displayname"));
    let root = XmlElement::new(NS_DAV, "propfind").with_child(prop);
    DavRequestSpec {
        method: "PROPFIND",
        path_or_url: principal_url.into(),
        depth: Some(DavDepth::Zero),
        content_type: "application/xml; charset=utf-8",
        if_match: None,
        if_none_match_star: false,
        body: serialize_xml_document(&root),
    }
}

/// Build a `PROPFIND` (`Depth: 1`) on `calendar-home-set` to enumerate available CalDAV
/// collections, their `sync-token`, `getctag`, supported components (`VEVENT`/`VTODO`), and ACL privileges.
pub fn build_list_collections_propfind(home_url: impl Into<String>) -> DavRequestSpec {
    let prop = XmlElement::new(NS_DAV, "prop")
        .with_child(XmlElement::new(NS_DAV, "resourcetype"))
        .with_child(XmlElement::new(NS_DAV, "displayname"))
        .with_child(XmlElement::new(NS_DAV, "sync-token"))
        .with_child(XmlElement::new(NS_CALSERVER, "getctag"))
        .with_child(XmlElement::new(NS_APPLE_ICAL, "calendar-color"))
        .with_child(XmlElement::new(NS_CALDAV, "calendar-description"))
        .with_child(XmlElement::new(NS_CALDAV, "calendar-timezone"))
        .with_child(XmlElement::new(NS_CALDAV, "supported-calendar-component-set"))
        .with_child(XmlElement::new(NS_DAV, "current-user-privilege-set"));
    let root = XmlElement::new(NS_DAV, "propfind").with_child(prop);
    DavRequestSpec {
        method: "PROPFIND",
        path_or_url: home_url.into(),
        depth: Some(DavDepth::One),
        content_type: "application/xml; charset=utf-8",
        if_match: None,
        if_none_match_star: false,
        body: serialize_xml_document(&root),
    }
}

/// Build a full-collection ETag manifest `PROPFIND` (`Depth: 1`) used as fallback when
/// a server does not support RFC 6578 `sync-collection` or returns `410 Gone` on an expired token.
pub fn build_collection_etag_propfind(collection_url: impl Into<String>) -> DavRequestSpec {
    let prop = XmlElement::new(NS_DAV, "prop")
        .with_child(XmlElement::new(NS_DAV, "resourcetype"))
        .with_child(XmlElement::new(NS_DAV, "getetag"))
        .with_child(XmlElement::new(NS_DAV, "sync-token"))
        .with_child(XmlElement::new(NS_CALSERVER, "getctag"));
    let root = XmlElement::new(NS_DAV, "propfind").with_child(prop);
    DavRequestSpec {
        method: "PROPFIND",
        path_or_url: collection_url.into(),
        depth: Some(DavDepth::One),
        content_type: "application/xml; charset=utf-8",
        if_match: None,
        if_none_match_star: false,
        body: serialize_xml_document(&root),
    }
}

/// Build an RFC 6578 `sync-collection` `REPORT` (`Depth: 0`) for incremental delta sync.
pub fn build_sync_collection_report(
    collection_url: impl Into<String>,
    sync_token: Option<&str>,
) -> DavRequestSpec {
    let prop = XmlElement::new(NS_DAV, "prop").with_child(XmlElement::new(NS_DAV, "getetag"));
    let root = XmlElement::new(NS_DAV, "sync-collection")
        .with_child(XmlElement::new(NS_DAV, "sync-token").with_text(sync_token.unwrap_or("")))
        .with_child(XmlElement::new(NS_DAV, "sync-level").with_text("1"))
        .with_child(prop);
    DavRequestSpec {
        method: "REPORT",
        path_or_url: collection_url.into(),
        depth: Some(DavDepth::Zero),
        content_type: "application/xml; charset=utf-8",
        if_match: None,
        if_none_match_star: false,
        body: serialize_xml_document(&root),
    }
}

/// Build an RFC 4791 `calendar-multiget` `REPORT` fetching `getetag` and `calendar-data`
/// for a batch of changed resource `href`s.
pub fn build_calendar_multiget_report(
    collection_url: impl Into<String>,
    hrefs: &[String],
) -> Result<DavRequestSpec> {
    if hrefs.is_empty() {
        return Err(Error::invalid("calendar-multiget requires at least one href"));
    }
    let prop = XmlElement::new(NS_DAV, "prop")
        .with_child(XmlElement::new(NS_DAV, "getetag"))
        .with_child(XmlElement::new(NS_CALDAV, "calendar-data"));
    let mut root = XmlElement::new(NS_CALDAV, "calendar-multiget").with_child(prop);
    for href in hrefs {
        root = root.with_child(XmlElement::new(NS_DAV, "href").with_text(href.as_str()));
    }
    Ok(DavRequestSpec {
        method: "REPORT",
        path_or_url: collection_url.into(),
        depth: Some(DavDepth::One),
        content_type: "application/xml; charset=utf-8",
        if_match: None,
        if_none_match_star: false,
        body: serialize_xml_document(&root),
    })
}

/// Build an RFC 4791 `calendar-query` `REPORT` filtering `VEVENT`s or `VTODO`s overlapping `[from_ms, to_ms)`.
pub fn build_time_range_query_report(
    collection_url: impl Into<String>,
    component: &str,
    from_ms: i64,
    to_ms: i64,
) -> Result<DavRequestSpec> {
    if !matches!(component, "VEVENT" | "VTODO") {
        return Err(Error::invalid("component must be VEVENT or VTODO"));
    }
    if from_ms >= to_ms {
        return Err(Error::invalid("calendar-query requires from_ms < to_ms"));
    }
    let start_utc = time::timestamp(from_ms)?.strftime("%Y%m%dT%H%M%SZ").to_string();
    let end_utc = time::timestamp(to_ms)?.strftime("%Y%m%dT%H%M%SZ").to_string();

    let prop = XmlElement::new(NS_DAV, "prop")
        .with_child(XmlElement::new(NS_DAV, "getetag"))
        .with_child(XmlElement::new(NS_CALDAV, "calendar-data"));
    let time_range = XmlElement::new(NS_CALDAV, "time-range")
        .with_attr("start", start_utc)
        .with_attr("end", end_utc);
    let inner_comp = XmlElement::new(NS_CALDAV, "comp-filter")
        .with_attr("name", component)
        .with_child(time_range);
    let vcal_filter = XmlElement::new(NS_CALDAV, "comp-filter")
        .with_attr("name", "VCALENDAR")
        .with_child(inner_comp);
    let filter = XmlElement::new(NS_CALDAV, "filter").with_child(vcal_filter);
    let root = XmlElement::new(NS_CALDAV, "calendar-query")
        .with_child(prop)
        .with_child(filter);

    Ok(DavRequestSpec {
        method: "REPORT",
        path_or_url: collection_url.into(),
        depth: Some(DavDepth::One),
        content_type: "application/xml; charset=utf-8",
        if_match: None,
        if_none_match_star: false,
        body: serialize_xml_document(&root),
    })
}

pub fn build_conditional_put(
    resource_url: impl Into<String>,
    ics_body: String,
    expected_etag: Option<String>,
) -> DavRequestSpec {
    let if_none_match_star = expected_etag.is_none();
    DavRequestSpec {
        method: "PUT",
        path_or_url: resource_url.into(),
        depth: None,
        content_type: "text/calendar; charset=utf-8",
        if_match: expected_etag,
        if_none_match_star,
        body: ics_body,
    }
}

pub fn build_conditional_delete(
    resource_url: impl Into<String>,
    expected_etag: Option<String>,
) -> DavRequestSpec {
    DavRequestSpec {
        method: "DELETE",
        path_or_url: resource_url.into(),
        depth: None,
        content_type: "text/plain; charset=utf-8",
        if_match: expected_etag,
        if_none_match_star: false,
        body: String::new(),
    }
}

pub fn normalize_etag(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_weak = trimmed.strip_prefix("W/").unwrap_or(trimmed).trim();
    without_weak.trim_matches('"').to_owned()
}

pub fn parse_http_status_line(raw: &str) -> Option<u16> {
    // e.g. "HTTP/1.1 200 OK" or "HTTP/2 404 Not Found"
    let mut parts = raw.split_whitespace();
    let proto = parts.next()?;
    if !proto.to_ascii_uppercase().starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse::<u16>().ok()
}

/// Parse an RFC 4918 / RFC 4791 / RFC 6578 `207 Multi-Status` XML body into structured items.
pub fn parse_multistatus_xml(xml_body: &str) -> Result<MultiStatusDocument> {
    let root = parse_xml_document(xml_body)?;
    if !root.name.matches(NS_DAV, "multistatus") {
        return Err(Error::invalid(format!(
            "expected DAV:multistatus root, found {}:{}",
            root.name.ns, root.name.local
        )));
    }

    let top_sync_token = root
        .child(NS_DAV, "sync-token")
        .map(|el| el.text_content().trim().to_owned())
        .filter(|s| !s.is_empty());

    let mut responses = Vec::new();
    for resp_el in root.children_matching(NS_DAV, "response") {
        let Some(href) = resp_el
            .child(NS_DAV, "href")
            .map(|el| el.text_content().trim().to_owned())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let mut item = DavResponseItem {
            href,
            status_code: 200,
            ..Default::default()
        };

        if let Some(top_status) = resp_el
            .child(NS_DAV, "status")
            .and_then(|el| parse_http_status_line(&el.text_content()))
        {
            item.status_code = top_status;
        }

        for propstat in resp_el.children_matching(NS_DAV, "propstat") {
            let ps_code = propstat
                .child(NS_DAV, "status")
                .and_then(|el| parse_http_status_line(&el.text_content()))
                .unwrap_or(200);
            if !(200..300).contains(&ps_code) {
                continue;
            }
            let Some(prop) = propstat.child(NS_DAV, "prop") else {
                continue;
            };
            extract_dav_props(prop, &mut item);
        }

        responses.push(item);
    }

    Ok(MultiStatusDocument {
        responses,
        sync_token: top_sync_token,
    })
}

fn extract_dav_props(prop: &XmlElement, item: &mut DavResponseItem) {
    if let Some(dn) = non_empty_text(prop.child(NS_DAV, "displayname")) {
        item.display_name = Some(dn);
    }
    if let Some(cup) = prop
        .child(NS_DAV, "current-user-principal")
        .and_then(|el| non_empty_text(el.child(NS_DAV, "href")))
    {
        item.current_user_principal = Some(cup);
    }
    if let Some(home) = prop
        .child(NS_CALDAV, "calendar-home-set")
        .and_then(|el| non_empty_text(el.child(NS_DAV, "href")))
    {
        item.calendar_home_set = Some(home);
    }
    if let Some(inbox) = prop
        .child(NS_CALDAV, "schedule-inbox-URL")
        .and_then(|el| non_empty_text(el.child(NS_DAV, "href")))
    {
        item.schedule_inbox_url = Some(inbox);
    }
    if let Some(outbox) = prop
        .child(NS_CALDAV, "schedule-outbox-URL")
        .and_then(|el| non_empty_text(el.child(NS_DAV, "href")))
    {
        item.schedule_outbox_url = Some(outbox);
    }
    if let Some(etag) = non_empty_text(prop.child(NS_DAV, "getetag")) {
        item.etag = Some(normalize_etag(&etag));
    }
    if let Some(ctag) = non_empty_text(prop.child(NS_CALSERVER, "getctag"))
        .or_else(|| non_empty_text(prop.child_any_ns("getctag")))
    {
        item.ctag = Some(normalize_etag(&ctag));
    }
    if let Some(st) = non_empty_text(prop.child(NS_DAV, "sync-token")) {
        item.sync_token = Some(st);
    }
    if let Some(color) = non_empty_text(prop.child(NS_APPLE_ICAL, "calendar-color"))
        .or_else(|| non_empty_text(prop.child_any_ns("calendar-color")))
    {
        item.calendar_color = Some(color);
    }
    if let Some(desc) = non_empty_text(prop.child(NS_CALDAV, "calendar-description")) {
        item.calendar_description = Some(desc);
    }
    if let Some(tz) = non_empty_text(prop.child(NS_CALDAV, "calendar-timezone")) {
        item.calendar_timezone = Some(tz);
    }
    if let Some(cal_data) = prop.child(NS_CALDAV, "calendar-data") {
        let raw = cal_data.text_content();
        if !raw.trim().is_empty() {
            item.calendar_data = Some(raw);
        }
    }
    if let Some(rt) = prop.child(NS_DAV, "resourcetype") {
        item.is_collection = rt.child(NS_DAV, "collection").is_some();
        item.is_calendar = rt.child(NS_CALDAV, "calendar").is_some();
    }
    if let Some(comp_set) = prop.child(NS_CALDAV, "supported-calendar-component-set") {
        for comp in comp_set.children_matching(NS_CALDAV, "comp") {
            if let Some(name) = comp.attributes.get("name") {
                let upper = name.trim().to_ascii_uppercase();
                if !item.supported_components.contains(&upper) {
                    item.supported_components.push(upper);
                }
            }
        }
    }
    if let Some(priv_set) = prop.child(NS_DAV, "current-user-privilege-set") {
        let all_granted = !priv_set.descendants(NS_DAV, "all").is_empty();
        item.privileges.can_read =
            all_granted || !priv_set.descendants(NS_DAV, "read").is_empty();
        item.privileges.can_write =
            all_granted || !priv_set.descendants(NS_DAV, "write").is_empty();
        item.privileges.can_write_content = item.privileges.can_write
            || !priv_set.descendants(NS_DAV, "write-content").is_empty();
        item.privileges.can_unbind =
            item.privileges.can_write || !priv_set.descendants(NS_DAV, "unbind").is_empty();
    }
}

fn non_empty_text(el: Option<&XmlElement>) -> Option<String> {
    let text = el?.text_content();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
