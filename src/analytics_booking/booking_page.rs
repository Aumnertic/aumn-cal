use super::booking_links::PublicBookingManifest;

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Render a zero-CDN, responsive, accessible HTML5 public booking portal for `GET /book/{slug}`.
/// Exposes ONLY the host's public booking link metadata and anonymized free slot timestamps!
pub fn render_public_booking_html(manifest: &PublicBookingManifest) -> String {
    let title = escape_html(&manifest.title);
    let desc = escape_html(&manifest.description);
    let slug = escape_html(&manifest.slug);
    let loc_badge = manifest
        .location
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|l| format!("<span class=\"badge\">{}</span>", escape_html(l)))
        .unwrap_or_default();

    let mut slots_html = String::new();
    if manifest.slots.is_empty() {
        slots_html.push_str(
            "<p class=\"empty\">No open slots in the current booking window. Please check back later.</p>",
        );
    } else {
        for slot in manifest.slots.iter().take(48) {
            let time_part = slot
                .guest_local_start
                .get(11..16)
                .unwrap_or(&slot.guest_local_start);
            slots_html.push_str(&format!(
                "<button type=\"button\" class=\"slot-btn\" data-ms=\"{}\" onclick=\"selectSlot(this, {}, '{} {}')\"><strong>{}</strong><span>{}</span></button>",
                slot.start_at_ms,
                slot.start_at_ms,
                escape_html(&slot.guest_date),
                escape_html(time_part),
                escape_html(&slot.guest_date),
                escape_html(time_part),
            ));
        }
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} — Book Time</title>
<style>
:root {{
  --bg: #0b1120;
  --panel: #111827;
  --border: #1f2937;
  --text: #f3f4f6;
  --muted: #9ca3af;
  --accent: #3b82f6;
  --accent-hover: #2563eb;
  --ok: #10b981;
}}
* {{ box-sizing: border-box; }}
body {{
  margin: 0;
  font-family: system-ui, -apple-system, sans-serif;
  background: var(--bg);
  color: var(--text);
  line-height: 1.5;
  padding: 2rem 1rem;
}}
.container {{
  max-width: 820px;
  margin: 0 auto;
  background: var(--panel);
  border: 1px solid var(--border);
  border-radius: 14px;
  padding: 1.75rem;
}}
.header {{ border-bottom: 1px solid var(--border); padding-bottom: 1rem; margin-bottom: 1.25rem; }}
h1 {{ margin: 0 0 0.4rem; font-size: 1.5rem; }}
.badges {{ display: flex; gap: 0.5rem; flex-wrap: wrap; margin-top: 0.5rem; }}
.badge {{
  font-size: 0.8rem;
  background: #1e293b;
  color: #cbd5e1;
  padding: 0.2rem 0.65rem;
  border-radius: 999px;
}}
.grid {{
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(145px, 1fr));
  gap: 0.6rem;
  max-height: 320px;
  overflow-y: auto;
  margin-bottom: 1.5rem;
}}
.slot-btn {{
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  background: #1e293b;
  color: var(--text);
  border: 1px solid #334155;
  border-radius: 8px;
  padding: 0.6rem 0.8rem;
  cursor: pointer;
  transition: border-color 0.15s, background 0.15s;
}}
.slot-btn:hover, .slot-btn.active {{
  border-color: var(--accent);
  background: #1e3a8a;
}}
.slot-btn span {{ color: var(--muted); font-size: 0.85rem; }}
form {{ display: grid; gap: 0.85rem; border-top: 1px solid var(--border); padding-top: 1.25rem; }}
label {{ font-size: 0.85rem; color: var(--muted); display: grid; gap: 0.3rem; }}
input, textarea {{
  background: #0f172a;
  border: 1px solid #334155;
  color: var(--text);
  border-radius: 8px;
  padding: 0.6rem 0.75rem;
  font-size: 0.95rem;
}}
button.submit {{
  background: var(--accent);
  color: white;
  border: none;
  border-radius: 8px;
  padding: 0.75rem 1.2rem;
  font-weight: 600;
  cursor: pointer;
}}
button.submit:hover {{ background: var(--accent-hover); }}
button.submit:disabled {{ opacity: 0.5; cursor: not-allowed; }}
#result {{ margin-top: 1rem; padding: 0.9rem; border-radius: 8px; display: none; white-space: pre-wrap; }}
#result.ok {{ display: block; background: rgba(16, 185, 129, 0.14); border: 1px solid var(--ok); }}
#result.err {{ display: block; background: rgba(239, 68, 68, 0.15); border: 1px solid #ef4444; }}
</style>
</head>
<body>
<main class="container">
  <section class="header">
    <h1>{title}</h1>
    <p style="margin:0;color:var(--muted)">{desc}</p>
    <div class="badges">
      <span class="badge">{dur} mins</span>
      <span class="badge">TZ: {gtz}</span>
      {loc_badge}
    </div>
  </section>
  <section>
    <h2 style="font-size:1.05rem;margin:0 0 0.75rem">Select an Available Time</h2>
    <div class="grid">{slots_html}</div>
  </section>
  <form id="book-form" onsubmit="submitBooking(event)">
    <input type="hidden" id="start_at_ms" required>
    <div id="chosen-label" style="font-size:0.9rem;color:#93c5fd">Click a slot above to select</div>
    <label>Your Name
      <input type="text" id="guest_name" required maxlength="120" placeholder="Ada Lovelace">
    </label>
    <label>Your Email
      <input type="email" id="guest_email" required maxlength="160" placeholder="ada@example.com">
    </label>
    <label>Notes (optional)
      <textarea id="guest_notes" rows="2" placeholder="Context or agenda topics"></textarea>
    </label>
    <button type="submit" class="submit" id="submit-btn" disabled>Confirm Booking</button>
  </form>
  <div id="result"></div>
</main>
<script>
const SLUG = "{slug}";
const TZ = Intl.DateTimeFormat().resolvedOptions().timeZone || "{gtz}";
function selectSlot(btn, ms, label) {{
  document.querySelectorAll('.slot-btn').forEach(b => b.classList.remove('active'));
  btn.classList.add('active');
  document.getElementById('start_at_ms').value = String(ms);
  document.getElementById('chosen-label').textContent = 'Selected: ' + label + ' (' + TZ + ')';
  document.getElementById('submit-btn').disabled = false;
}}
async function submitBooking(ev) {{
  ev.preventDefault();
  const out = document.getElementById('result');
  const startMs = Number(document.getElementById('start_at_ms').value);
  if (!startMs) return;
  const payload = {{
    start_at_ms: startMs,
    guest_name: document.getElementById('guest_name').value,
    guest_email: document.getElementById('guest_email').value,
    guest_timezone: TZ,
    guest_notes: document.getElementById('guest_notes').value
  }};
  const res = await fetch('/book/' + encodeURIComponent(SLUG) + '/reserve', {{
    method: 'POST',
    headers: {{ 'Content-Type': 'application/json' }},
    body: JSON.stringify(payload)
  }});
  const data = await res.json();
  if (res.ok) {{
    out.className = 'ok';
    out.textContent = 'Booked (' + data.status + ')! Reservation ID: ' + data.reservation_id + '\nCancel token: ' + data.cancel_token;
    document.getElementById('submit-btn').disabled = true;
  }} else {{
    out.className = 'err';
    out.textContent = data.error || 'Booking failed';
  }}
}}
</script>
</body>
</html>"#,
        dur = manifest.duration_mins,
        gtz = escape_html(&manifest.guest_timezone),
    )
}
