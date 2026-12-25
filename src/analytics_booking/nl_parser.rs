use crate::{
    auth::Actor,
    db::{self, Db},
    error::{Error, Result},
    events::{self, Event, EventFields, NewEvent},
    recurrence::{
        Frequency, RRuleSpec, Weekday, WeekdayNum,
        parser::format_rrule_spec,
    },
    time,
    todos::{self, Lists, NewTodo, Todo, TodoFields},
};
use jiff::{
    civil::{Date, Time},
    tz::TimeZone,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NlEntityKind {
    Event,
    Todo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParsedNaturalInput {
    pub kind: NlEntityKind,
    pub title: String,
    pub category: String,
    pub location: Option<String>,
    pub all_day: bool,
    pub start_at_ms: Option<i64>,
    pub end_at_ms: Option<i64>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub due_date: Option<String>,
    pub due_at_ms: Option<i64>,
    pub rrule: Option<String>,
    pub priority: u8,
    pub reminders: Vec<u32>,
    pub confidence: f64,
    pub extracted_clauses: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NlParseRequest {
    pub input: String,
    pub timezone: Option<String>,
    pub reference_now_ms: Option<i64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NlQuickAddRequest {
    pub input: String,
    pub timezone: Option<String>,
    pub reference_now_ms: Option<i64>,
    /// When true, create as `tentative` proposal; when false (default for human CLI), create `confirmed` / `todo`.
    #[serde(default)]
    pub as_proposal: bool,
    pub list_slug: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NlQuickAddResponse {
    pub parsed: ParsedNaturalInput,
    pub created_event: Option<Event>,
    pub created_todo: Option<Todo>,
}

/// Parse a free-form English or Chinese natural-language calendar/todo string into structured fields.
///
/// Examples:
/// - `"Lunch with Sarah tomorrow 12:30-13:30 at Cafe Nero #personal !p2 remind 15m"`
/// - `"每周三下午2点到3点半 机器学习组会 @理科楼201 #class !p3"`
/// - `"todo: Submit OS lab report by 2027-07-12 23:59 !urgent #deadline"`
/// - `"All day 2027-08-10 to 2027-08-12 Hackathon Summit at Hangzhou #contest"`
pub fn parse_natural_language(
    raw_input: &str,
    timezone_name: &str,
    reference_now_ms: i64,
) -> Result<ParsedNaturalInput> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(Error::invalid("natural-language input cannot be empty"));
    }
    let zone = time::zone(timezone_name)?;
    let anchor_date = time::day_of(reference_now_ms, &zone)?;

    let mut working = trimmed.to_owned();
    let mut clauses = Vec::<String>::new();

    // 1. Check explicit `todo:` / `task:` / `待办:` prefix.
    let mut forced_todo = false;
    for pfx in ["todo:", "task:", "TODO:", "TASK:", "待办:", "待办："] {
        if let Some(rest) = working.strip_prefix(pfx) {
            forced_todo = true;
            working = rest.trim().to_owned();
            clauses.push("prefix:todo".into());
            break;
        }
    }

    // 2. Extract `#category` tag.
    let mut category: Option<String> = None;
    working = strip_tokens(&working, |tok| {
        if let Some(tag) = tok.strip_prefix('#') {
            if let Some(cat) = normalize_category_tag(tag) {
                category = Some(cat.to_owned());
                clauses.push(format!("category:{cat}"));
                return true;
            }
        }
        false
    });

    // 3. Extract `!p0..3` / `!urgent` / `!high` / `!low` priority markers.
    let mut priority: Option<u8> = None;
    working = strip_tokens(&working, |tok| {
        let low = tok.to_ascii_lowercase();
        let p = match low.as_str() {
            "!p0" | "!low" => Some(0),
            "!p1" => Some(1),
            "!p2" | "!medium" => Some(2),
            "!p3" | "!high" | "!urgent" | "!critical" => Some(3),
            _ => None,
        };
        if let Some(val) = p {
            priority = Some(val);
            clauses.push(format!("priority:{val}"));
            true
        } else {
            false
        }
    });
    if priority.is_none() && (working.contains("紧急") || working.to_ascii_lowercase().contains("urgent")) {
        priority = Some(3);
    }

    // 4. Extract reminders (`remind 15m` / `remind 10m,30m` / `提前15分钟提醒`).
    let mut reminders = Vec::<u32>::new();
    working = extract_reminders_clause(&working, &mut reminders, &mut clauses);

    // 5. Extract location (`@Place` without email domain, or trailing `at <Place>`).
    let mut location: Option<String> = None;
    working = extract_location_clause(&working, &mut location, &mut clauses);

    // 6. Extract recurrence (`every weekday`, `every 2 weeks`, `daily`, `weekly`, `每天`, `每周三`, etc.).
    let (after_rec, rrule_spec, implied_rec_weekday) =
        extract_recurrence_clause(&working, &mut clauses);
    working = after_rec;
    let rrule = rrule_spec.as_ref().map(|s| format!("RRULE:{}", format_rrule_spec(s)));

    // 7. Extract all-day marker (`all day`, `all-day`, `全天`).
    let mut all_day = false;
    for kw in ["all-day", "all day", "All day", "ALL DAY", "全天"] {
        if working.contains(kw) {
            all_day = true;
            working = working.replacen(kw, " ", 1);
            clauses.push("all_day:true".into());
            break;
        }
    }

    // 8. Extract date (or `YYYY-MM-DD to YYYY-MM-DD` range) and clock time / range / duration.
    let (after_dates, start_d, end_d_opt, had_by_due_kw) =
        extract_dates_clause(&working, anchor_date, implied_rec_weekday, &mut clauses)?;
    working = after_dates;

    let (after_times, clock_span, duration_override_mins) =
        extract_clock_and_duration_clause(&working, &mut clauses);
    working = after_times;

    let clean_title = finalize_clean_title(&working);
    let lower_full = trimmed.to_ascii_lowercase();
    let is_deadline_intent = forced_todo
        || had_by_due_kw
        || lower_full.contains("submit ")
        || lower_full.contains(" ddl")
        || trimmed.contains("提交")
        || trimmed.contains("截止");

    let resolved_cat = category.unwrap_or_else(|| {
        if is_deadline_intent {
            "deadline".into()
        } else if lower_full.contains("lunch") || lower_full.contains("gym") || trimmed.contains("聚餐") {
            "personal".into()
        } else if lower_full.contains("class") || lower_full.contains("lecture") || trimmed.contains("课") || trimmed.contains("组会") {
            "class".into()
        } else if lower_full.contains("meet") || lower_full.contains("sync") || trimmed.contains("会") {
            "meeting".into()
        } else {
            "general".into()
        }
    });

    let resolved_prio = priority.unwrap_or(if is_deadline_intent { 3 } else { 2 });

    // Decide Todo vs Event:
    if (forced_todo || (had_by_due_kw && clock_span.is_none() && rrule.is_none())) && !all_day {
        let mut due_date = None;
        let mut due_at_ms = None;
        if let Some(d) = start_d {
            if let Some(((sh, sm), _)) = clock_span {
                due_at_ms = Some(local_hm_ms(d, sh, sm, &zone)?);
            } else {
                due_date = Some(d.to_string());
            }
        }
        let confidence = if start_d.is_some() { 0.92 } else { 0.78 };
        return Ok(ParsedNaturalInput {
            kind: NlEntityKind::Todo,
            title: clean_title,
            category: resolved_cat,
            location,
            all_day: false,
            start_at_ms: None,
            end_at_ms: None,
            start_date: None,
            end_date: None,
            due_date,
            due_at_ms,
            rrule: None,
            priority: resolved_prio,
            reminders,
            confidence,
            extracted_clauses: clauses,
        });
    }

    let eff_date = start_d.unwrap_or(anchor_date);
    if all_day || (clock_span.is_none() && end_d_opt.is_some()) {
        let last_inclusive = end_d_opt.unwrap_or(eff_date);
        let exclusive_end = last_inclusive
            .tomorrow()
            .map_err(Error::invalid)?;
        return Ok(ParsedNaturalInput {
            kind: NlEntityKind::Event,
            title: clean_title,
            category: resolved_cat,
            location,
            all_day: true,
            start_at_ms: None,
            end_at_ms: None,
            start_date: Some(eff_date.to_string()),
            end_date: Some(exclusive_end.to_string()),
            due_date: None,
            due_at_ms: None,
            rrule,
            priority: resolved_prio,
            reminders,
            confidence: if start_d.is_some() { 0.90 } else { 0.72 },
            extracted_clauses: clauses,
        });
    }

    let ((sh, sm), maybe_end_hm) = clock_span.unwrap_or(((9, 0), None));
    let start_ms = local_hm_ms(eff_date, sh, sm, &zone)?;
    let end_ms = if let Some((eh, em)) = maybe_end_hm {
        let raw_end = local_hm_ms(eff_date, eh, em, &zone)?;
        if raw_end > start_ms {
            raw_end
        } else {
            // Cross-midnight span (e.g. 23:00-01:00)
            let next_d = eff_date.tomorrow().map_err(Error::invalid)?;
            local_hm_ms(next_d, eh, em, &zone)?
        }
    } else {
        let dur_mins = duration_override_mins.unwrap_or(60);
        start_ms + i64::from(dur_mins) * 60_000
    };

    let confidence = match (start_d.is_some(), clock_span.is_some()) {
        (true, true) => 0.95,
        (true, false) | (false, true) => 0.84,
        (false, false) => 0.65,
    };

    if reminders.is_empty() {
        reminders.push(15);
    }

    Ok(ParsedNaturalInput {
        kind: NlEntityKind::Event,
        title: clean_title,
        category: resolved_cat,
        location,
        all_day: false,
        start_at_ms: Some(start_ms),
        end_at_ms: Some(end_ms),
        start_date: None,
        end_date: None,
        due_date: None,
        due_at_ms: None,
        rrule,
        priority: resolved_prio,
        reminders,
        confidence,
        extracted_clauses: clauses,
    })
}

/// Parse and immediately persist a natural-language event or todo into `cal.db`!
pub fn quick_add_natural_language(
    db: &Db,
    req: NlQuickAddRequest,
    actor: Actor,
    default_timezone: &str,
    configured_lists: &Lists,
) -> Result<NlQuickAddResponse> {
    let tz = req.timezone.as_deref().unwrap_or(default_timezone);
    let now_ms = req.reference_now_ms.unwrap_or_else(db::now_ms);
    let parsed = parse_natural_language(&req.input, tz, now_ms)?;

    match parsed.kind {
        NlEntityKind::Event => {
            let ev = events::create(
                db,
                NewEvent {
                    source_ref: Some("nl-quick-add".into()),
                    external_id: None,
                    fields: EventFields {
                        title: parsed.title.clone(),
                        description: String::new(),
                        location: parsed.location.clone(),
                        category: parsed.category.clone(),
                        event_kind: "span".into(),
                        all_day: parsed.all_day,
                        start_at_ms: parsed.start_at_ms,
                        end_at_ms: parsed.end_at_ms,
                        start_date: parsed.start_date.clone(),
                        end_date: parsed.end_date.clone(),
                        timezone: Some(tz.to_owned()),
                        rrule: parsed.rrule.clone(),
                        priority: parsed.priority,
                        confidence: req.as_proposal.then_some(parsed.confidence),
                        reminders: parsed.reminders.clone(),
                    },
                },
                actor,
                req.as_proposal,
                tz,
            )?;
            Ok(NlQuickAddResponse {
                parsed,
                created_event: Some(ev),
                created_todo: None,
            })
        }
        NlEntityKind::Todo => {
            let list_slug = req.list_slug.unwrap_or_else(|| {
                if configured_lists.contains_key("inbox") {
                    "inbox".into()
                } else {
                    configured_lists
                        .keys()
                        .next()
                        .cloned()
                        .unwrap_or_else(|| "inbox".into())
                }
            });
            let td = todos::create(
                db,
                NewTodo {
                    source_ref: Some("nl-quick-add".into()),
                    external_id: None,
                    fields: TodoFields {
                        list_slug,
                        parent_id: None,
                        title: parsed.title.clone(),
                        notes: String::new(),
                        due_date: parsed.due_date.clone(),
                        due_at_ms: parsed.due_at_ms,
                        scheduled_event_id: None,
                        goal_id: None,
                        tracked_item_id: None,
                        priority: parsed.priority,
                    },
                },
                actor,
                req.as_proposal,
                configured_lists,
            )?;
            Ok(NlQuickAddResponse {
                parsed,
                created_event: None,
                created_todo: Some(td),
            })
        }
    }
}

fn normalize_category_tag(raw: &str) -> Option<&'static str> {
    match raw.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase().as_str() {
        "class" | "course" | "lecture" | "课程" => Some("class"),
        "deadline" | "ddl" | "due" | "截止" => Some("deadline"),
        "meeting" | "meet" | "sync" | "会议" => Some("meeting"),
        "contest" | "hackathon" | "竞赛" => Some("contest"),
        "personal" | "life" | "个人" => Some("personal"),
        "infra" | "ops" | "运维" => Some("infra"),
        "general" => Some("general"),
        _ => None,
    }
}

fn strip_tokens<F: FnMut(&str) -> bool>(input: &str, mut pred: F) -> String {
    let mut kept = Vec::new();
    for tok in input.split_whitespace() {
        if !pred(tok) {
            kept.push(tok);
        }
    }
    kept.join(" ")
}

fn extract_reminders_clause(
    input: &str,
    reminders: &mut Vec<u32>,
    clauses: &mut Vec<String>,
) -> String {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut kept = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i].eq_ignore_ascii_case("remind")
            && let Some(&next) = tokens.get(i + 1)
        {
            let mut matched = false;
            for part in next.split(',') {
                if let Some(m) = parse_short_duration_mins(part) {
                    reminders.push(m);
                    matched = true;
                }
            }
            if matched {
                clauses.push(format!("reminders:{:?}", reminders));
                i += 2;
                continue;
            }
        }
        if let Some(rest) = tokens[i].strip_prefix("提前")
            && let Some(num_part) = rest.strip_suffix("分钟提醒").or_else(|| rest.strip_suffix("分钟"))
            && let Ok(mins) = num_part.parse::<u32>()
        {
            reminders.push(mins);
            clauses.push(format!("reminder_zh:{mins}m"));
            i += 1;
            continue;
        }
        kept.push(tokens[i]);
        i += 1;
    }
    kept.join(" ")
}

fn parse_short_duration_mins(tok: &str) -> Option<u32> {
    let low = tok.trim().to_ascii_lowercase();
    if let Some(m) = low.strip_suffix("min").or_else(|| low.strip_suffix('m')) {
        m.parse::<u32>().ok().filter(|&v| v <= 40_320)
    } else if let Some(h) = low.strip_suffix("hr").or_else(|| low.strip_suffix('h')) {
        h.parse::<u32>().ok().map(|v| v * 60).filter(|&v| v <= 40_320)
    } else {
        None
    }
}

fn extract_location_clause(
    input: &str,
    location: &mut Option<String>,
    clauses: &mut Vec<String>,
) -> String {
    // 1. `@Location` token (when `@` is at start of a whitespace token, e.g. `@理科楼201` or `@Zoom`).
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut kept = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if let Some(place) = tok.strip_prefix('@')
            && !place.is_empty()
            && !place.contains('@')
            && location.is_none()
        {
            *location = Some(place.to_owned());
            clauses.push(format!("location:{place}"));
            continue;
        }
        kept.push(tok);
    }
    let joined = kept.join(" ");
    if location.is_some() {
        return joined;
    }

    // 2. ` at <Place>` phrase before end or before temporal keywords (`every`, `count`, `until`).
    if let Some(idx) = joined.rfind(" at ") {
        let before = &joined[..idx];
        let after = joined[idx + 4..].trim();
        if !after.is_empty() {
            let stop_words = [" every ", " count ", " until ", " daily", " weekly"];
            let mut loc_end = after.len();
            let low_after = after.to_ascii_lowercase();
            for sw in stop_words {
                if let Some(pos) = low_after.find(sw) {
                    loc_end = loc_end.min(pos);
                }
            }
            let place = after[..loc_end].trim();
            let tail = after[loc_end..].trim();
            if !place.is_empty() {
                *location = Some(place.to_owned());
                clauses.push(format!("location:{place}"));
                return if tail.is_empty() {
                    before.to_owned()
                } else {
                    format!("{before} {tail}")
                };
            }
        }
    }
    joined
}

fn extract_recurrence_clause(
    input: &str,
    clauses: &mut Vec<String>,
) -> (String, Option<RRuleSpec>, Option<Weekday>) {
    // Check Chinese recurrence prefixes (`每天`, `每个工作日`, `每周一`..`每周日`).
    let zh_weekdays: &[(&str, Weekday)] = &[
        ("每周一", Weekday::Mo),
        ("每周二", Weekday::Tu),
        ("每周三", Weekday::We),
        ("每周四", Weekday::Th),
        ("每周五", Weekday::Fr),
        ("每周六", Weekday::Sa),
        ("每周日", Weekday::Su),
        ("每周天", Weekday::Su),
    ];
    for &(pat, wd) in zh_weekdays {
        if input.contains(pat) {
            let mut spec = RRuleSpec::new(Frequency::Weekly);
            spec.by_day = vec![WeekdayNum::plain(wd)];
            clauses.push(format!("rrule:{pat}"));
            return (input.replacen(pat, " ", 1), Some(spec), Some(wd));
        }
    }
    if input.contains("每个工作日") || input.contains("每工作日") {
        let mut spec = RRuleSpec::new(Frequency::Weekly);
        spec.by_day = [Weekday::Mo, Weekday::Tu, Weekday::We, Weekday::Th, Weekday::Fr]
            .into_iter()
            .map(WeekdayNum::plain)
            .collect();
        clauses.push("rrule:weekdays_zh".into());
        let cleaned = input.replace("每个工作日", " ").replace("每工作日", " ");
        return (cleaned, Some(spec), None);
    }
    if input.contains("每天") || input.contains("每日") {
        let spec = RRuleSpec::new(Frequency::Daily);
        clauses.push("rrule:daily_zh".into());
        let cleaned = input.replace("每天", " ").replace("每日", " ");
        return (cleaned, Some(spec), None);
    }

    // English trailing `every ...` or standalone `daily` / `weekly`.
    let low = input.to_ascii_lowercase();
    if let Some(pos) = low.find(" every ") {
        let head = input[..pos].trim().to_owned();
        let tail = input[pos + 1..].trim();
        if let Ok(spec) = crate::auto_scheduler::compile_schedule_shorthand(tail) {
            let first_wd = spec.by_day.first().map(|b| b.weekday);
            clauses.push(format!("rrule:{tail}"));
            return (head, Some(spec), first_wd);
        }
    }
    (input.to_owned(), None, None)
}

fn extract_dates_clause(
    input: &str,
    anchor: Date,
    implied_wd: Option<Weekday>,
    clauses: &mut Vec<String>,
) -> Result<(String, Option<Date>, Option<Date>, bool)> {
    let mut text = input.to_owned();
    let mut had_by_due = false;

    // 1. Check `YYYY-MM-DD to YYYY-MM-DD` range or single `YYYY-MM-DD`.
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut found_dates = Vec::<(usize, Date)>::new();
    for (idx, tok) in tokens.iter().enumerate() {
        let clean = tok.trim_matches(|c: char| c == ',' || c == ';');
        let norm = clean.replace('/', "-");
        if norm.len() == 10
            && norm.as_bytes()[4] == b'-'
            && norm.as_bytes()[7] == b'-'
            && let Ok(d) = time::date(&norm)
        {
            found_dates.push((idx, d));
        }
    }

    if !found_dates.is_empty() {
        let first_idx = found_dates[0].0;
        if first_idx > 0 && matches!(tokens[first_idx - 1].to_ascii_lowercase().as_str(), "by" | "due" | "before") {
            had_by_due = true;
        }
        let mut drop_indices = std::collections::BTreeSet::new();
        drop_indices.insert(first_idx);
        if had_by_due {
            drop_indices.insert(first_idx - 1);
        }
        let mut second_date = None;
        if found_dates.len() >= 2 {
            let second_idx = found_dates[1].0;
            second_date = Some(found_dates[1].1);
            drop_indices.insert(second_idx);
            if second_idx == first_idx + 2
                && matches!(tokens[first_idx + 1].to_ascii_lowercase().as_str(), "to" | "-" | "until" | "至")
            {
                drop_indices.insert(first_idx + 1);
            }
        }
        let remaining = tokens
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !drop_indices.contains(i))
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join(" ");
        clauses.push(format!("date:{}", found_dates[0].1));
        return Ok((remaining, Some(found_dates[0].1), second_date, had_by_due));
    }

    // 2. Relative keywords (`day after tomorrow`, `tomorrow`, `today`, `后天`, `明天`, `今天`, `下周一..日`, `next monday..sunday`).
    let rel_phrases: &[(&str, i64)] = &[
        ("day after tomorrow", 2),
        ("后天", 2),
        ("tomorrow", 1),
        ("明天", 1),
        ("明日", 1),
        ("today", 0),
        ("tonight", 0),
        ("今天", 0),
        ("今晚", 0),
    ];
    let low = text.to_ascii_lowercase();
    for &(phrase, offset) in rel_phrases {
        if let Some(pos) = low.find(phrase) {
            let d = anchor
                .checked_add(jiff::Span::new().days(offset))
                .map_err(Error::invalid)?;
            text.replace_range(pos..pos + phrase.len(), " ");
            clauses.push(format!("rel_date:{phrase}->{d}"));
            return Ok((text, Some(d), None, false));
        }
    }

    // 3. `next <weekday>` or `下周<一..日>` or `本周<一..日>`.
    let wd_specs: &[(&str, &str, i8)] = &[
        ("next monday", "下周一", 1),
        ("next tuesday", "下周二", 2),
        ("next wednesday", "下周三", 3),
        ("next thursday", "下周四", 4),
        ("next friday", "下周五", 5),
        ("next saturday", "下周六", 6),
        ("next sunday", "下周日", 7),
    ];
    let cur_iso = anchor.weekday().to_monday_one_offset();
    for &(en_pat, zh_pat, target_iso) in wd_specs {
        if let Some(pos) = low.find(en_pat) {
            let mut delta = i64::from(target_iso - cur_iso);
            if delta <= 0 {
                delta += 7;
            }
            let d = anchor.checked_add(jiff::Span::new().days(delta)).map_err(Error::invalid)?;
            text.replace_range(pos..pos + en_pat.len(), " ");
            clauses.push(format!("weekday:{en_pat}->{d}"));
            return Ok((text, Some(d), None, false));
        }
        if let Some(pos) = text.find(zh_pat) {
            let days_to_next_mon = i64::from(8 - cur_iso);
            let delta = days_to_next_mon + i64::from(target_iso - 1);
            let d = anchor.checked_add(jiff::Span::new().days(delta)).map_err(Error::invalid)?;
            text.replace_range(pos..pos + zh_pat.len(), " ");
            clauses.push(format!("weekday:{zh_pat}->{d}"));
            return Ok((text, Some(d), None, false));
        }
    }

    if let Some(wd) = implied_wd {
        let target_iso = (wd as i8) + 1;
        let mut delta = i64::from(target_iso - cur_iso);
        if delta < 0 {
            delta += 7;
        }
        let d = anchor.checked_add(jiff::Span::new().days(delta)).map_err(Error::invalid)?;
        return Ok((text, Some(d), None, false));
    }

    Ok((text, None, None, false))
}

type ClockPair = ((i8, i8), Option<(i8, i8)>);

fn extract_clock_and_duration_clause(
    input: &str,
    clauses: &mut Vec<String>,
) -> (String, Option<ClockPair>, Option<u32>) {
    let mut duration_mins: Option<u32> = None;

    // 1. Check Chinese clock patterns like `下午2点到3点半` / `上午10点` / `90分钟`.
    let mut text = input.to_owned();
    for unit_sfx in ["分钟", "小时"] {
        if let Some(u_pos) = text.find(unit_sfx) {
            let prefix = &text[..u_pos];
            let digits: String = prefix
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if !digits.is_empty()
                && let Ok(val) = digits.parse::<u32>()
            {
                let start_byte = u_pos - digits.len();
                let mult = if unit_sfx == "小时" { 60 } else { 1 };
                duration_mins = Some((val * mult).clamp(5, 1440));
                clauses.push(format!("duration:{val}{unit_sfx}"));
                text.replace_range(start_byte..u_pos + unit_sfx.len(), " ");
                break;
            }
        }
    }

    if let Some((cleaned, pair)) = try_extract_chinese_clock_range(&text) {
        clauses.push(format!("clock_zh:{:?}", pair));
        return (cleaned, Some(pair), duration_mins);
    }

    // 2. Scan whitespace tokens for English time ranges (`12:30-13:30`, `9am-11am`, `14:00`, `2:30pm`) and `for 90m`.
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut kept = Vec::with_capacity(tokens.len());
    let mut clock: Option<ClockPair> = None;
    let mut i = 0usize;

    while i < tokens.len() {
        let tok = tokens[i];
        if tok.eq_ignore_ascii_case("for")
            && let Some(&next) = tokens.get(i + 1)
            && let Some(m) = parse_short_duration_mins(next)
        {
            duration_mins = Some(m);
            clauses.push(format!("duration:{m}m"));
            i += 2;
            continue;
        }
        if clock.is_none() {
            if let Some((left, right)) = tok.split_once('-').or_else(|| tok.split_once('–')) {
                if let (Some(s_hm), Some(e_hm)) = (parse_single_clock_token(left), parse_single_clock_token(right)) {
                    clock = Some((s_hm, Some(e_hm)));
                    clauses.push(format!("clock_range:{tok}"));
                    i += 1;
                    continue;
                }
            }
            if let Some(s_hm) = parse_single_clock_token(tok) {
                clock = Some((s_hm, None));
                clauses.push(format!("clock:{tok}"));
                i += 1;
                continue;
            }
        }
        kept.push(tok);
        i += 1;
    }

    (kept.join(" "), clock, duration_mins)
}

fn parse_single_clock_token(raw: &str) -> Option<(i8, i8)> {
    let low = raw.trim().trim_matches(',').to_ascii_lowercase();
    let (body, is_pm, is_am) = if let Some(b) = low.strip_suffix("pm") {
        (b, true, false)
    } else if let Some(b) = low.strip_suffix("am") {
        (b, false, true)
    } else {
        (low.as_str(), false, false)
    };

    let (mut h, m) = if let Some((hs, ms)) = body.split_once(':') {
        (hs.parse::<i8>().ok()?, ms.parse::<i8>().ok()?)
    } else if is_pm || is_am {
        (body.parse::<i8>().ok()?, 0)
    } else {
        return None;
    };

    if is_pm && (1..=11).contains(&h) {
        h += 12;
    } else if is_am && h == 12 {
        h = 0;
    }
    ((0..=23).contains(&h) && (0..=59).contains(&m)).then_some((h, m))
}

fn try_extract_chinese_clock_range(text: &str) -> Option<(String, ClockPair)> {
    // Match `[上午|下午|晚上]?<H>点[半|<M>分]?([到|至][下午|晚上]?<H2>点[半|<M2>分]?)?`
    let chars: Vec<char> = text.chars().collect();
    let dian_pos = chars.iter().position(|&c| c == '点')?;
    if dian_pos == 0 || !chars[dian_pos - 1].is_ascii_digit() {
        return None;
    }

    let mut start_idx = dian_pos - 1;
    if start_idx > 0 && chars[start_idx - 1].is_ascii_digit() {
        start_idx -= 1;
    }
    let h1_str: String = chars[start_idx..dian_pos].iter().collect();
    let mut h1: i8 = h1_str.parse().ok()?;

    let mut pm1 = false;
    if start_idx >= 2 {
        let pfx: String = chars[start_idx - 2..start_idx].iter().collect();
        if matches!(pfx.as_str(), "下午" | "晚上" | "傍晚") {
            pm1 = true;
            start_idx -= 2;
        } else if matches!(pfx.as_str(), "上午" | "早上" | "早晨") {
            start_idx -= 2;
        }
    }
    if pm1 && (1..=11).contains(&h1) {
        h1 += 12;
    }

    let mut end_idx = dian_pos + 1;
    let m1 = if chars.get(end_idx) == Some(&'半') {
        end_idx += 1;
        30
    } else {
        0
    };

    let mut end_hm: Option<(i8, i8)> = None;
    if matches!(chars.get(end_idx), Some(&'到' | &'至' | &'-')) {
        let mut cur = end_idx + 1;
        let mut pm2 = pm1;
        if cur + 2 <= chars.len() {
            let pfx2: String = chars[cur..cur + 2].iter().collect();
            if matches!(pfx2.as_str(), "下午" | "晚上") {
                pm2 = true;
                cur += 2;
            } else if pfx2 == "上午" {
                pm2 = false;
                cur += 2;
            }
        }
        let d2_start = cur;
        while cur < chars.len() && chars[cur].is_ascii_digit() {
            cur += 1;
        }
        if cur > d2_start && chars.get(cur) == Some(&'点') {
            let h2_str: String = chars[d2_start..cur].iter().collect();
            if let Ok(mut h2) = h2_str.parse::<i8>() {
                if pm2 && (1..=11).contains(&h2) {
                    h2 += 12;
                }
                cur += 1;
                let m2 = if chars.get(cur) == Some(&'半') {
                    cur += 1;
                    30
                } else {
                    0
                };
                end_hm = Some((h2, m2));
                end_idx = cur;
            }
        }
    }

    let mut remaining = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        if i < start_idx || i >= end_idx {
            remaining.push(c);
        } else if i == start_idx {
            remaining.push(' ');
        }
    }
    Some((remaining, ((h1, m1), end_hm)))
}

fn local_hm_ms(date: Date, hour: i8, minute: i8, zone: &TimeZone) -> Result<i64> {
    let t = Time::new(hour, minute, 0, 0).map_err(Error::invalid)?;
    Ok(zone
        .to_ambiguous_zoned(date.to_datetime(t))
        .compatible()
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}

fn finalize_clean_title(raw: &str) -> String {
    let collapsed = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, '-' | ',' | ';' | ':'))
        .trim()
        .to_owned();
    if collapsed.is_empty() {
        "(untitled)".into()
    } else {
        collapsed
    }
}
