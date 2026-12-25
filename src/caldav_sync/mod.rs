pub mod client;
pub mod conflict;
pub mod delta_engine;
pub mod ical_poller;
pub mod protocol;
pub mod xml;

use crate::{db::Db, error::Result};
pub use client::{CalDavHttpClient, DavAuth, DiscoveredAccountEndpoints, DiscoveredCollection};
pub use conflict::{
    ConflictStrategy, FieldDecision, FieldWinner, MergeAction, MergeOutcome, SyncEventSnapshot,
    resolve_three_way,
};
pub use delta_engine::{
    CalDavAccount, CalDavBinding, CalDavCollection, ConflictLogEntry, DeltaPlan, NewCalDavAccount,
    ReconcileReport, create_account, list_accounts, list_conflicts, plan_collection_delta,
    reconcile_collection_changes, upsert_collection,
};
pub use ical_poller::{
    IcalSubscription, NewIcalSubscription, PollOutcome, ProviderFlavor, apply_polled_feed,
    due_subscriptions, get_subscription, list_subscriptions, normalize_and_validate_feed_url,
    parse_provider_feed, poll_subscription_http, register_subscription,
};
pub use protocol::{
    DavDepth, DavPrivileges, DavRequestSpec, DavResponseItem, MultiStatusDocument,
    build_calendar_home_propfind, build_calendar_multiget_report, build_collection_etag_propfind,
    build_conditional_delete, build_conditional_put, build_list_collections_propfind,
    build_principal_discovery_propfind, build_sync_collection_report,
    build_time_range_query_report, parse_multistatus_xml,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileCollectionRequest {
    pub account_id: String,
    pub collection_href: String,
    pub display_name: String,
    #[serde(default)]
    pub strategy: ConflictStrategy,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub multistatus_xml_pages: Vec<String>,
    #[serde(default)]
    pub deleted_hrefs: Vec<String>,
    pub next_sync_token: Option<String>,
    pub next_ctag: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ReconcileCollectionResponse {
    pub collection: CalDavCollection,
    pub report: ReconcileReport,
}

pub fn handle_reconcile_payload(
    db: &Db,
    req: ReconcileCollectionRequest,
    default_tz: &str,
) -> Result<ReconcileCollectionResponse> {
    let collection = upsert_collection(
        db,
        &req.account_id,
        &req.collection_href,
        &req.display_name,
        None,
        None,
        None,
        req.read_only,
    )?;
    let parsed_pages = req
        .multistatus_xml_pages
        .iter()
        .map(|xml_str| parse_multistatus_xml(xml_str))
        .collect::<Result<Vec<_>>>()?;
    let report = reconcile_collection_changes(
        db,
        &collection.id,
        req.strategy,
        &parsed_pages,
        &req.deleted_hrefs,
        req.next_sync_token.as_deref(),
        req.next_ctag.as_deref(),
        default_tz,
    )?;
    let refreshed = upsert_collection(
        db,
        &req.account_id,
        &req.collection_href,
        &req.display_name,
        req.next_sync_token.as_deref(),
        req.next_ctag.as_deref(),
        None,
        req.read_only,
    )?;
    Ok(ReconcileCollectionResponse {
        collection: refreshed,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Actor,
        db::Db,
        events::{self, Edit, EventFields, EventQuery},
        time,
    };
    use serde_json::Map;

    #[test]
    fn xml_rejects_xxe_and_parses_multistatus_propfind_and_sync_collection() {
        let xxe = "<?xml version=\"1.0\"?><!DOCTYPE foo [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]><D:multistatus xmlns:D=\"DAV:\">&xxe;</D:multistatus>";
        assert!(xml::parse_xml_document(xxe).is_err());

        let req = build_sync_collection_report("/dav/calendars/user/work/", Some("https://dav.example/sync/42"));
        assert_eq!(req.method, "REPORT");
        assert!(req.body.contains("sync-collection"));
        assert!(req.body.contains("https://dav.example/sync/42"));

        let ms_xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:a="http://apple.com/ns/ical/">
          <d:response>
            <d:href>/dav/calendars/user/work/</d:href>
            <d:propstat>
              <d:prop>
                <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
                <d:displayname>Work &amp; Ops</d:displayname>
                <cs:getctag>"ctag-101"</cs:getctag>
                <a:calendar-color>#3B82F6FF</a:calendar-color>
                <c:supported-calendar-component-set>
                  <c:comp name="VEVENT"/>
                </c:supported-calendar-component-set>
                <d:current-user-privilege-set>
                  <d:privilege><d:read/></d:privilege>
                  <d:privilege><d:write-content/></d:privilege>
                </d:current-user-privilege-set>
              </d:prop>
              <d:status>HTTP/1.1 200 OK</d:status>
            </d:propstat>
          </d:response>
          <d:response>
            <d:href>/dav/calendars/user/work/ev-1.ics</d:href>
            <d:propstat>
              <d:prop><d:getetag>W/"etag-ev1-v1"</d:getetag></d:prop>
              <d:status>HTTP/1.1 200 OK</d:status>
            </d:propstat>
          </d:response>
          <d:response>
            <d:href>/dav/calendars/user/work/ev-deleted.ics</d:href>
            <d:status>HTTP/1.1 404 Not Found</d:status>
          </d:response>
          <d:sync-token>https://dav.example/sync/43</d:sync-token>
        </d:multistatus>"#;

        let doc = parse_multistatus_xml(ms_xml).unwrap();
        assert_eq!(doc.sync_token.as_deref(), Some("https://dav.example/sync/43"));
        assert_eq!(doc.responses.len(), 3);
        assert!(doc.responses[0].is_calendar);
        assert_eq!(doc.responses[0].display_name.as_deref(), Some("Work & Ops"));
        assert_eq!(doc.responses[0].ctag.as_deref(), Some("ctag-101"));
        assert!(doc.responses[0].privileges.can_write_content);
        assert_eq!(doc.responses[1].etag.as_deref(), Some("etag-ev1-v1"));
        assert_eq!(doc.responses[2].status_code, 404);
    }

    #[test]
    fn three_way_merge_auto_merges_disjoint_fields_and_reconciles_sqlite() {
        let base_fields = EventFields {
            title: "Design Review".into(),
            description: "Initial agenda".into(),
            location: Some("Room 101".into()),
            category: "meeting".into(),
            event_kind: "span".into(),
            all_day: false,
            start_at_ms: Some(1_800_000_000_000),
            end_at_ms: Some(1_800_003_600_000),
            start_date: None,
            end_date: None,
            timezone: Some("UTC".into()),
            rrule: None,
            priority: 2,
            confidence: None,
            reminders: vec![15],
        };
        let base = SyncEventSnapshot {
            uid: "merge-uid@aumn".into(),
            fields: base_fields.clone(),
            status: "confirmed".into(),
            sequence: 1,
            updated_at_ms: 1_000,
            etag: Some("e1".into()),
        };

        // Local edited description & reminders; Remote edited location & title.
        let mut local = base.clone();
        local.fields.description = "Updated agenda with RFC links".into();
        local.fields.reminders = vec![5, 15];
        local.sequence = 2;
        local.updated_at_ms = 2_000;

        let mut remote = base.clone();
        remote.fields.title = "Q2 Architecture Review".into();
        remote.fields.location = Some("Zoom Room B".into());
        remote.sequence = 2;
        remote.updated_at_ms = 2_500;
        remote.etag = Some("e2".into());

        let outcome = resolve_three_way(
            Some(&base),
            &local,
            &remote,
            ConflictStrategy::FieldLevelThreeWay,
        );
        assert_eq!(outcome.collision_count, 0);
        assert_eq!(outcome.action, MergeAction::ApplyMergedAndPushRemote);
        assert_eq!(outcome.merged.fields.title, "Q2 Architecture Review");
        assert_eq!(outcome.merged.fields.location.as_deref(), Some("Zoom Room B"));
        assert_eq!(outcome.merged.fields.description, "Updated agenda with RFC links");
        assert_eq!(outcome.merged.fields.reminders, vec![5, 15]);

        // End-to-end DB reconciliation test
        let db = Db::open(":memory:".as_ref()).unwrap();
        let acc = create_account(
            &db,
            NewCalDavAccount {
                name: "Nextcloud".into(),
                provider_kind: "nextcloud".into(),
                server_url: "https://cloud.example.com/remote.php/dav".into(),
                username: "alice".into(),
                conflict_strategy: ConflictStrategy::FieldLevelThreeWay,
            },
        )
        .unwrap();

        let initial_multiget = r#"<?xml version="1.0" encoding="utf-8"?>
        <D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
          <D:response>
            <D:href>/remote.php/dav/calendars/alice/personal/item1.ics</D:href>
            <D:propstat>
              <D:prop>
                <D:getetag>"etag-v1"</D:getetag>
                <C:calendar-data><![CDATA[BEGIN:VCALENDAR
VERSION:2.0
BEGIN:VEVENT
UID:nc-item-1@aumn
SEQUENCE:0
DTSTART:20270610T100000Z
DTEND:20270610T110000Z
SUMMARY:Team Sync
LOCATION:Desk
END:VEVENT
END:VCALENDAR]]></C:calendar-data>
              </D:prop>
              <D:status>HTTP/1.1 200 OK</D:status>
            </D:propstat>
          </D:response>
        </D:multistatus>"#;

        let res1 = handle_reconcile_payload(
            &db,
            ReconcileCollectionRequest {
                account_id: acc.id.clone(),
                collection_href: "/remote.php/dav/calendars/alice/personal/".into(),
                display_name: "Personal".into(),
                strategy: ConflictStrategy::FieldLevelThreeWay,
                read_only: false,
                multistatus_xml_pages: vec![initial_multiget.into()],
                deleted_hrefs: vec![],
                next_sync_token: Some("sync-tok-1".into()),
                next_ctag: Some("ctag-1".into()),
            },
            "UTC",
        )
        .unwrap();
        assert_eq!(res1.report.created_local, 1);

        // Edit description locally, while remote changes location in sync-tok-2 -> 3-way merge!
        let stored_events = db.read(|c| events::list(c, &EventQuery::default())).unwrap();
        assert_eq!(stored_events.len(), 1);
        let mut patch_map = Map::new();
        patch_map.insert("description".into(), "Local notes added".into());
        events::edit(
            &db,
            &stored_events[0].id,
            Edit {
                version: stored_events[0].version,
                fields: patch_map,
            },
            Actor::Human,
            "UTC",
            None,
        )
        .unwrap();

        let second_multiget = initial_multiget
            .replace("etag-v1", "etag-v2")
            .replace("LOCATION:Desk", "LOCATION:auditorium");
        let res2 = handle_reconcile_payload(
            &db,
            ReconcileCollectionRequest {
                account_id: acc.id,
                collection_href: "/remote.php/dav/calendars/alice/personal/".into(),
                display_name: "Personal".into(),
                strategy: ConflictStrategy::FieldLevelThreeWay,
                read_only: false,
                multistatus_xml_pages: vec![second_multiget],
                deleted_hrefs: vec![],
                next_sync_token: Some("sync-tok-2".into()),
                next_ctag: Some("ctag-2".into()),
            },
            "UTC",
        )
        .unwrap();
        assert_eq!(res2.report.updated_local, 1);
        assert_eq!(res2.report.outbound_requests.len(), 1);
        assert_eq!(res2.report.outbound_requests[0].method, "PUT");

        let merged_ev = db
            .read(|c| events::Event::get(c, &stored_events[0].id))
            .unwrap();
        assert_eq!(merged_ev.fields.description, "Local notes added");
        assert_eq!(merged_ev.fields.location.as_deref(), Some("auditorium"));
    }

    #[test]
    fn webcal_subscription_poller_caches_etags_extracts_apple_metadata_and_cancels_vanished() {
        let normalized =
            normalize_and_validate_feed_url("webcal://p42-caldav.icloud.com/published/2/abc").unwrap();
        assert_eq!(normalized.scheme(), "https");
        assert!(normalize_and_validate_feed_url("http://example.com/cal.ics").is_err());
        assert!(normalize_and_validate_feed_url("https://169.254.169.254/latest").is_err());

        let db = Db::open(":memory:".as_ref()).unwrap();
        let sub = register_subscription(
            &db,
            NewIcalSubscription {
                name: "iCloud Shared".into(),
                feed_url: "webcal://p42-caldav.icloud.com/published/2/abc".into(),
                provider_flavor: None,
                default_category: "personal".into(),
                refresh_interval_secs: Some(900),
            },
        )
        .unwrap();
        assert_eq!(sub.provider_flavor, ProviderFlavor::AppleWebcal);

        let feed_v1 = concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n",
            "X-WR-CALNAME:Family Calendar\r\nX-WR-TIMEZONE:Asia/Tokyo\r\n",
            "REFRESH-INTERVAL;VALUE=DURATION:PT20M\r\n",
            "BEGIN:VEVENT\r\nUID:apple-1@icloud\r\n",
            "DTSTART:20270801T090000\r\nDTEND:20270801T103000\r\n",
            "SUMMARY:Shinkansen Trip\r\n",
            "X-APPLE-STRUCTURED-LOCATION;VALUE=URI;X-TITLE=\"Tokyo Station\":geo:35.6812,139.7671\r\n",
            "END:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:apple-2@icloud\r\n",
            "DTSTART;VALUE=DATE:20270802\r\nDTEND;VALUE=DATE:20270803\r\n",
            "SUMMARY:Kyoto Day\r\nEND:VEVENT\r\n",
            "END:VCALENDAR\r\n"
        );

        let out1 = apply_polled_feed(
            &db,
            &sub.id,
            false,
            Some("etag-1"),
            None,
            Some(feed_v1),
            "Asia/Shanghai",
        )
        .unwrap();
        assert_eq!(out1.created, 2);
        assert_eq!(out1.remote_cal_name.as_deref(), Some("Family Calendar"));
        assert_eq!(out1.remote_timezone.as_deref(), Some("Asia/Tokyo"));

        // 304 Not Modified short-circuits cleanly
        let out_304 = apply_polled_feed(&db, &sub.id, true, Some("etag-1"), None, None, "Asia/Shanghai").unwrap();
        assert!(out_304.not_modified);

        // Feed v2 drops apple-2@icloud -> vanished item cancelled automatically!
        let feed_v2 = concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n",
            "X-WR-CALNAME:Family Calendar\r\nX-WR-TIMEZONE:Asia/Tokyo\r\n",
            "BEGIN:VEVENT\r\nUID:apple-1@icloud\r\n",
            "DTSTART:20270801T090000\r\nDTEND:20270801T103000\r\n",
            "SUMMARY:Shinkansen Trip\r\n",
            "X-APPLE-STRUCTURED-LOCATION;VALUE=URI;X-TITLE=\"Tokyo Station\":geo:35.6812,139.7671\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let out2 = apply_polled_feed(
            &db,
            &sub.id,
            false,
            Some("etag-2"),
            None,
            Some(feed_v2),
            "Asia/Shanghai",
        )
        .unwrap();
        assert_eq!(out2.unchanged, 1);
        assert_eq!(out2.vanished_cancelled, 1);

        let tokyo = time::zone("Asia/Tokyo").unwrap();
        let active = events::range(
            &db,
            &EventQuery::default(),
            time::parse_in("2027-08-01T00:00:00", &tokyo).unwrap(),
            time::parse_in("2027-08-05T00:00:00", &tokyo).unwrap(),
        )
        .unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].event.fields.location.as_deref(), Some("Tokyo Station"));
    }
}
