pub mod booking_links;
pub mod booking_page;
pub mod group_finder;
pub mod nl_parser;
pub mod time_analytics;

pub use booking_links::{
    BookableSlot, BookingLink, CancelBookingRequest, NewBookingLink, PublicBookingManifest,
    PublicSlotsQuery, ReservationConfirmation, ReserveSlotRequest, cancel_public_booking,
    compute_bookable_slots, create_booking_link, delete_booking_link, list_booking_links,
    reserve_public_slot, validate_booking_slug,
};
pub use booking_page::render_public_booking_html;
pub use group_finder::{
    GroupMeetingQuery, GroupMeetingReport, GroupSlotCandidate, ParticipantBusyInput,
    ParticipantLocalView, export_host_vfreebusy_ics, find_group_meeting_slots,
    parse_vfreebusy_intervals,
};
pub use nl_parser::{
    NlEntityKind, NlParseRequest, NlQuickAddRequest, NlQuickAddResponse, ParsedNaturalInput,
    parse_natural_language, quick_add_natural_language,
};
pub use time_analytics::{
    AnalyticsQuery, BackToBackChain, CategoryBreakdown, DailyWorkloadPoint, GoalTimeInvestment,
    TimeAnalyticsReport, TodoVelocitySummary, compute_time_analytics, render_analytics_markdown,
    render_analytics_svg,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Actor,
        auto_scheduler::types::LocalClockRange,
        db::Db,
        events::{self, EventFields, EventQuery, NewEvent},
        time,
    };
    use std::collections::BTreeMap;

    #[test]
    fn time_analytics_detects_b2b_chains_category_entropy_after_hours_and_renders_svg() {
        let db = Db::open(":memory:".as_ref()).unwrap();
        let tz = "Asia/Shanghai";
        let zone = time::zone(tz).unwrap();

        // Schedule 3 back-to-back meetings + 1 evening infra deployment on Wednesday 2027-07-07
        for (title, cat, s_str, e_str) in [
            ("Standup", "meeting", "2027-07-07T09:00:00", "2027-07-07T09:30:00"),
            ("Design Sync", "meeting", "2027-07-07T09:35:00", "2027-07-07T10:30:00"),
            ("Partner Call", "meeting", "2027-07-07T10:35:00", "2027-07-07T11:30:00"),
            ("Night Cutover", "infra", "2027-07-07T20:00:00", "2027-07-07T21:30:00"),
        ] {
            events::create(
                &db,
                NewEvent {
                    source_ref: None,
                    external_id: None,
                    fields: EventFields {
                        title: title.into(),
                        description: String::new(),
                        location: None,
                        category: cat.into(),
                        event_kind: "span".into(),
                        all_day: false,
                        start_at_ms: Some(time::parse_in(s_str, &zone).unwrap()),
                        end_at_ms: Some(time::parse_in(e_str, &zone).unwrap()),
                        start_date: None,
                        end_date: None,
                        timezone: Some(tz.into()),
                        rrule: None,
                        priority: 2,
                        confidence: None,
                        reminders: vec![],
                    },
                },
                Actor::Human,
                false,
                tz,
            )
            .unwrap();
        }

        let from_ms = time::parse_in("2027-07-07T00:00:00", &zone).unwrap();
        let to_ms = time::parse_in("2027-07-09T00:00:00", &zone).unwrap();
        let rep = compute_time_analytics(
            &db,
            AnalyticsQuery {
                from_ms,
                to_ms,
                workday_start_hour: Some(9),
                workday_end_hour: Some(18),
                min_focus_block_mins: Some(60),
            },
            tz,
        )
        .unwrap();

        assert_eq!(rep.total_days, 2);
        assert_eq!(rep.back_to_back_chains.len(), 1);
        assert_eq!(rep.back_to_back_chains[0].chain_length, 3);
        assert_eq!(rep.after_hours_mins, 90);
        assert!(rep.category_entropy_bits > 0.5);
        assert!(rep.svg_chart.starts_with("<svg"));
        assert!(rep.markdown_summary.contains("Focus Health Score"));
    }

    #[test]
    fn booking_links_enforce_buffers_daily_caps_prevent_double_booking_and_verify_cancel_token() {
        let db = Db::open(":memory:".as_ref()).unwrap();
        let tz = "America/New_York";
        let zone = time::zone(tz).unwrap();
        let now_ms = time::parse_in("2027-07-12T08:00:00", &zone).unwrap();

        let link = create_booking_link(
            &db,
            NewBookingLink {
                slug: "office-hours".into(),
                title: "Office Hours".into(),
                description: "1:1 Architecture mentoring".into(),
                location: Some("Google Meet".into()),
                category: "meeting".into(),
                duration_mins: 30,
                slot_step_mins: 30,
                buffer_before_mins: 15,
                buffer_after_mins: 15,
                min_notice_mins: 60,
                max_advance_days: 7,
                max_bookings_per_day: 1,
                allowed_weekdays: vec![0, 1, 2, 3, 4],
                daily_windows: vec![LocalClockRange::hm(10, 0, 12, 0)],
                respect_workdays: true,
                auto_confirm: true,
            },
        )
        .unwrap();

        let day_end = time::parse_in("2027-07-13T00:00:00", &zone).unwrap();
        let manifest = compute_bookable_slots(
            &db,
            &link.slug,
            PublicSlotsQuery {
                from_ms: Some(now_ms),
                to_ms: Some(day_end),
                guest_timezone: Some("Europe/London".into()),
            },
            tz,
            now_ms,
        )
        .unwrap();
        assert_eq!(manifest.slots.len(), 4); // 10:00, 10:30, 11:00, 11:30 EDT -> 15:00..16:30 BST
        let html = render_public_booking_html(&manifest);
        assert!(html.contains("Office Hours"));

        let chosen_start = manifest.slots[0].start_at_ms;
        let conf = reserve_public_slot(
            &db,
            &link.slug,
            ReserveSlotRequest {
                start_at_ms: chosen_start,
                guest_name: "Grace Hopper".into(),
                guest_email: "grace@navy.mil".into(),
                guest_timezone: Some("Europe/London".into()),
                guest_notes: "Compiler discussion".into(),
            },
            tz,
            now_ms,
        )
        .unwrap();
        assert!(conf.ics_invite.contains("METHOD:REQUEST"));

        // Second booking on the same day must be rejected because `max_bookings_per_day = 1`!
        let second_attempt = reserve_public_slot(
            &db,
            &link.slug,
            ReserveSlotRequest {
                start_at_ms: manifest.slots[2].start_at_ms,
                guest_name: "Alan Turing".into(),
                guest_email: "alan@bletchley.uk".into(),
                guest_timezone: None,
                guest_notes: String::new(),
            },
            tz,
            now_ms,
        );
        assert!(second_attempt.is_err());

        // Bad cancel token is forbidden; valid HMAC cancel token frees the day's quota!
        assert!(
            cancel_public_booking(
                &db,
                &link.slug,
                CancelBookingRequest {
                    reservation_id: conf.reservation_id.clone(),
                    cancel_token: "0000badtoken".into(),
                    reason: None,
                }
            )
            .is_err()
        );
        cancel_public_booking(
            &db,
            &link.slug,
            CancelBookingRequest {
                reservation_id: conf.reservation_id,
                cancel_token: conf.cancel_token,
                reason: Some("Rescheduling".into()),
            },
        )
        .unwrap();

        let reopened = compute_bookable_slots(
            &db,
            &link.slug,
            PublicSlotsQuery {
                from_ms: Some(now_ms),
                to_ms: Some(day_end),
                guest_timezone: None,
            },
            tz,
            now_ms,
        )
        .unwrap();
        assert_eq!(reopened.slots.len(), 4);
    }

    #[test]
    fn bilingual_nl_parser_and_multi_timezone_group_finder_work_end_to_end() {
        let db = Db::open(":memory:".as_ref()).unwrap();
        let tz = "Asia/Shanghai";
        let zone = time::zone(tz).unwrap();
        let lists = BTreeMap::from([(String::from("inbox"), String::from("@default"))]);
        let ref_now = time::parse_in("2027-07-12T09:00:00", &zone).unwrap();

        // 1. English event with location, tag, priority, and reminder
        let r1 = quick_add_natural_language(
            &db,
            NlQuickAddRequest {
                input: "Lunch with Sarah tomorrow 12:30-13:30 at Cafe Nero #personal !p2 remind 20m".into(),
                timezone: None,
                reference_now_ms: Some(ref_now),
                as_proposal: false,
                list_slug: None,
            },
            Actor::Human,
            tz,
            &lists,
        )
        .unwrap();
        let ev1 = r1.created_event.unwrap();
        assert_eq!(ev1.fields.title, "Lunch with Sarah");
        assert_eq!(ev1.fields.location.as_deref(), Some("Cafe Nero"));
        assert_eq!(ev1.fields.category, "personal");
        assert_eq!(ev1.fields.reminders, vec![20]);

        // 2. Chinese recurring seminar with `@location` and `#class`
        let r2 = quick_add_natural_language(
            &db,
            NlQuickAddRequest {
                input: "每周三下午2点到3点半 机器学习组会 @理科楼201 #class !p3 提前15分钟提醒".into(),
                timezone: None,
                reference_now_ms: Some(ref_now),
                as_proposal: false,
                list_slug: None,
            },
            Actor::Human,
            tz,
            &lists,
        )
        .unwrap();
        let ev2 = r2.created_event.unwrap();
        assert_eq!(ev2.fields.title, "机器学习组会");
        assert_eq!(ev2.fields.location.as_deref(), Some("理科楼201"));
        assert_eq!(ev2.fields.rrule.as_deref(), Some("RRULE:FREQ=WEEKLY;BYDAY=WE"));

        // 3. Deadline todo
        let r3 = quick_add_natural_language(
            &db,
            NlQuickAddRequest {
                input: "todo: Submit OS lab report by 2027-07-15 23:59 !urgent #deadline".into(),
                timezone: None,
                reference_now_ms: Some(ref_now),
                as_proposal: false,
                list_slug: None,
            },
            Actor::Human,
            tz,
            &lists,
        )
        .unwrap();
        assert!(r3.created_todo.is_some());
        assert_eq!(events::range(&db, &EventQuery::default(), ref_now, ref_now + 7 * 86_400_000).unwrap().len(), 2);

        // 4. Multi-timezone VFREEBUSY export & group meeting finder across Shanghai + London
        let vfb = export_host_vfreebusy_ics(
            &db,
            ref_now,
            ref_now + 3 * 86_400_000,
            Some("host@aumn.dev"),
        )
        .unwrap();
        assert!(vfb.contains("BEGIN:VFREEBUSY"));

        let group = find_group_meeting_slots(
            &db,
            GroupMeetingQuery {
                from_ms: time::parse_in("2027-07-13T00:00:00", &zone).unwrap(),
                to_ms: time::parse_in("2027-07-14T00:00:00", &zone).unwrap(),
                duration_mins: 60,
                step_mins: 60,
                include_local_host: true,
                participants: vec![ParticipantBusyInput {
                    participant_id: "london-peer".into(),
                    timezone: "Europe/London".into(),
                    required: true,
                    busy_intervals: vec![],
                    vfreebusy_ics: Some(vfb),
                }],
                max_suggestions: 5,
            },
            tz,
        )
        .unwrap();
        assert!(!group.candidates.is_empty());
        // Best fairness slot between Shanghai (UTC+8) and London (UTC+1, BST) should fall around 16:00-17:00 CST / 09:00-10:00 BST!
        assert!(group.candidates[0].timezone_fairness_score > 75.0);
    }
}
