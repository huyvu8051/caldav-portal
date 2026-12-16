//! The portal as a CalDAV client.
//!
//! Speaks RFC 4791/4918 directly to caldav-rs as the user: `MKCALENDAR` and
//! `DELETE` for collection lifecycle, plus `PROPFIND`, `REPORT`, `PUT` and
//! `DELETE` for the `/mcp` endpoint.

use chrono::{DateTime, NaiveDate, Utc};
use quick_xml::events::Event as XmlEvent;
use quick_xml::Reader;
use serde::Serialize;

#[derive(Clone)]
pub struct CaldavClient {
    base: String,
    http: reqwest::Client,
}

#[derive(Debug)]
pub enum Error {
    /// RFC 4918 5.1: 405 on MKCALENDAR when the collection already exists.
    AlreadyExists,
    Unauthorized,
    NotFound,
    PreconditionFailed,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::AlreadyExists => write!(f, "that calendar already exists"),
            Error::Unauthorized => write!(f, "the CalDAV credentials were refused"),
            Error::NotFound => write!(f, "resource not found"),
            Error::PreconditionFailed => write!(f, "resource changed concurrently (ETag mismatch)"),
            Error::Other(s) => write!(f, "{s}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CalendarInfo {
    pub href: String,
    pub display_name: String,
    pub ctag: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarObject {
    pub href: String,
    pub etag: Option<String>,
    pub ical: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BusyPeriod {
    pub start: String,
    pub end: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ParsedEvent {
    pub uid: String,
    pub summary: String,
    pub start: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    pub all_day: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rrule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewEvent {
    pub uid: String,
    pub summary: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub description: Option<String>,
    pub location: Option<String>,
    pub rrule: Option<String>,
    pub reminder_minutes: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct EventPatch {
    pub summary: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub all_day: Option<bool>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub rrule: Option<String>,
}

impl CaldavClient {
    pub fn new(base: &str) -> Self {
        CaldavClient {
            base: base.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .expect("reqwest client builds"),
        }
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            path.to_string()
        } else {
            format!("{}/{}", self.base, path.trim_start_matches('/'))
        }
    }

    /// `MKCALENDAR` at `collection`, as `username`.
    pub async fn make_calendar(
        &self,
        username: &str,
        password: &str,
        collection: &str,
        display_name: &str,
    ) -> Result<(), Error> {
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8" ?>
<C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:set><D:prop><D:displayname>{}</D:displayname></D:prop></D:set>
</C:mkcalendar>"#,
            escape_xml(display_name)
        );

        let res = self
            .http
            .request(
                reqwest::Method::from_bytes(b"MKCALENDAR").expect("MKCALENDAR is a valid method"),
                self.url(collection),
            )
            .basic_auth(username, Some(password))
            .header("content-type", "application/xml; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;

        match res.status().as_u16() {
            201 => Ok(()),
            401 => Err(Error::Unauthorized),
            405 => Err(Error::AlreadyExists),
            s => {
                let body = res.text().await.unwrap_or_default();
                Err(Error::Other(format!("MKCALENDAR: HTTP {s}: {body}")))
            }
        }
    }

    /// Remove a collection and everything in it (RFC 4918 9.6). 404 counts as success.
    pub async fn delete_calendar(
        &self,
        username: &str,
        password: &str,
        collection: &str,
    ) -> Result<(), Error> {
        let res = self
            .http
            .delete(self.url(collection))
            .basic_auth(username, Some(password))
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;

        match res.status().as_u16() {
            204 | 404 => Ok(()),
            401 => Err(Error::Unauthorized),
            s => {
                let body = res.text().await.unwrap_or_default();
                Err(Error::Other(format!("DELETE: HTTP {s}: {body}")))
            }
        }
    }

    /// List calendar collections under `/calendars/{username}/`.
    pub async fn list_calendars(
        &self,
        username: &str,
        password: &str,
    ) -> Result<Vec<CalendarInfo>, Error> {
        let home = format!("/calendars/{username}/");
        let body = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:CS="http://calendarserver.org/ns/">
  <D:prop>
    <D:resourcetype/>
    <D:displayname/>
    <CS:getctag/>
  </D:prop>
</D:propfind>"#;

        let res = self
            .http
            .request(
                reqwest::Method::from_bytes(b"PROPFIND").expect("PROPFIND"),
                self.url(&home),
            )
            .basic_auth(username, Some(password))
            .header("Depth", "1")
            .header("content-type", "application/xml; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;

        match res.status().as_u16() {
            207 => {
                let xml = res.text().await.map_err(|e| Error::Other(e.to_string()))?;
                parse_calendars_multistatus(&xml)
            }
            401 => Err(Error::Unauthorized),
            404 => Ok(Vec::new()),
            s => {
                let body = res.text().await.unwrap_or_default();
                Err(Error::Other(format!("PROPFIND: HTTP {s}: {body}")))
            }
        }
    }

    /// Query VEVENTs overlapping `[start_ical_utc, end_ical_utc)`, expanded by caldav-rs.
    pub async fn query_events(
        &self,
        username: &str,
        password: &str,
        collection: &str,
        start_ical_utc: &str,
        end_ical_utc: &str,
    ) -> Result<Vec<CalendarObject>, Error> {
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:prop>
    <D:getetag/>
    <C:calendar-data>
      <C:expand start="{s}" end="{e}"/>
    </C:calendar-data>
  </D:prop>
  <C:filter>
    <C:comp-filter name="VCALENDAR">
      <C:comp-filter name="VEVENT">
        <C:time-range start="{s}" end="{e}"/>
      </C:comp-filter>
    </C:comp-filter>
  </C:filter>
</C:calendar-query>"#,
            s = escape_xml(start_ical_utc),
            e = escape_xml(end_ical_utc),
        );

        let res = self
            .http
            .request(
                reqwest::Method::from_bytes(b"REPORT").expect("REPORT"),
                self.url(collection),
            )
            .basic_auth(username, Some(password))
            .header("Depth", "1")
            .header("content-type", "application/xml; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;

        match res.status().as_u16() {
            207 => {
                let xml = res.text().await.map_err(|e| Error::Other(e.to_string()))?;
                parse_objects_multistatus(&xml)
            }
            401 => Err(Error::Unauthorized),
            404 => Err(Error::NotFound),
            s => {
                let body = res.text().await.unwrap_or_default();
                Err(Error::Other(format!(
                    "REPORT calendar-query: HTTP {s}: {body}"
                )))
            }
        }
    }

    /// Look up the unexpanded master resource carrying `uid` in `collection`.
    pub async fn find_event_by_uid(
        &self,
        username: &str,
        password: &str,
        collection: &str,
        uid: &str,
    ) -> Result<Option<CalendarObject>, Error> {
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:prop>
    <D:getetag/>
    <C:calendar-data/>
  </D:prop>
  <C:filter>
    <C:comp-filter name="VCALENDAR">
      <C:comp-filter name="VEVENT">
        <C:prop-filter name="UID">
          <C:text-match collation="i;octet">{}</C:text-match>
        </C:prop-filter>
      </C:comp-filter>
    </C:comp-filter>
  </C:filter>
</C:calendar-query>"#,
            escape_xml(uid),
        );

        let res = self
            .http
            .request(
                reqwest::Method::from_bytes(b"REPORT").expect("REPORT"),
                self.url(collection),
            )
            .basic_auth(username, Some(password))
            .header("Depth", "1")
            .header("content-type", "application/xml; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;

        match res.status().as_u16() {
            207 => {
                let xml = res.text().await.map_err(|e| Error::Other(e.to_string()))?;
                Ok(parse_objects_multistatus(&xml)?.into_iter().next())
            }
            401 => Err(Error::Unauthorized),
            404 => Err(Error::NotFound),
            s => {
                let body = res.text().await.unwrap_or_default();
                Err(Error::Other(format!("REPORT uid lookup: HTTP {s}: {body}")))
            }
        }
    }

    /// Write an iCalendar object with optional conditional headers.
    pub async fn put_event(
        &self,
        username: &str,
        password: &str,
        href: &str,
        ical: &str,
        if_match: Option<&str>,
        if_none_match: bool,
    ) -> Result<Option<String>, Error> {
        let mut req = self
            .http
            .put(self.url(href))
            .basic_auth(username, Some(password))
            .header("content-type", "text/calendar; charset=utf-8");
        if if_none_match {
            req = req.header("If-None-Match", "*");
        } else if let Some(etag) = if_match {
            req = req.header("If-Match", etag);
        }

        let res = req
            .body(ical.to_string())
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;

        match res.status().as_u16() {
            200 | 201 | 204 => {
                let etag = res
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                Ok(etag)
            }
            401 => Err(Error::Unauthorized),
            404 => Err(Error::NotFound),
            412 => Err(Error::PreconditionFailed),
            s => {
                let body = res.text().await.unwrap_or_default();
                Err(Error::Other(format!("PUT: HTTP {s}: {body}")))
            }
        }
    }

    /// Delete a single calendar object.
    pub async fn delete_event(
        &self,
        username: &str,
        password: &str,
        href: &str,
        if_match: Option<&str>,
    ) -> Result<(), Error> {
        let mut req = self
            .http
            .delete(self.url(href))
            .basic_auth(username, Some(password));
        if let Some(etag) = if_match {
            req = req.header("If-Match", etag);
        }

        let res = req.send().await.map_err(|e| Error::Other(e.to_string()))?;

        match res.status().as_u16() {
            200 | 204 => Ok(()),
            401 => Err(Error::Unauthorized),
            404 => Err(Error::NotFound),
            412 => Err(Error::PreconditionFailed),
            s => {
                let body = res.text().await.unwrap_or_default();
                Err(Error::Other(format!("DELETE event: HTTP {s}: {body}")))
            }
        }
    }

    /// RFC 4791 `free-busy-query` on `collection`.
    pub async fn free_busy(
        &self,
        username: &str,
        password: &str,
        collection: &str,
        start_ical_utc: &str,
        end_ical_utc: &str,
    ) -> Result<Vec<BusyPeriod>, Error> {
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<C:free-busy-query xmlns:C="urn:ietf:params:xml:ns:caldav">
  <C:time-range start="{}" end="{}"/>
</C:free-busy-query>"#,
            escape_xml(start_ical_utc),
            escape_xml(end_ical_utc),
        );

        let res = self
            .http
            .request(
                reqwest::Method::from_bytes(b"REPORT").expect("REPORT"),
                self.url(collection),
            )
            .basic_auth(username, Some(password))
            .header("Depth", "1")
            .header("content-type", "application/xml; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;

        match res.status().as_u16() {
            200 => {
                let text = res.text().await.map_err(|e| Error::Other(e.to_string()))?;
                Ok(parse_freebusy(&text))
            }
            401 => Err(Error::Unauthorized),
            404 => Err(Error::NotFound),
            s => {
                let body = res.text().await.unwrap_or_default();
                Err(Error::Other(format!("REPORT free-busy: HTTP {s}: {body}")))
            }
        }
    }
}

// ---- XML parsing ----

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn local_name(raw: &[u8]) -> &[u8] {
    match raw.iter().rposition(|&b| b == b':') {
        Some(i) => &raw[i + 1..],
        None => raw,
    }
}

fn parse_calendars_multistatus(xml: &str) -> Result<Vec<CalendarInfo>, Error> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut out = Vec::new();

    let mut in_response = false;
    let mut in_resourcetype = false;
    let mut field: Option<&'static str> = None;

    let mut href = String::new();
    let mut display_name = String::new();
    let mut ctag = String::new();
    let mut is_calendar = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                match name {
                    b"response" => {
                        in_response = true;
                        href.clear();
                        display_name.clear();
                        ctag.clear();
                        is_calendar = false;
                    }
                    b"resourcetype" if in_response => in_resourcetype = true,
                    b"calendar" if in_resourcetype => is_calendar = true,
                    b"href" if in_response => field = Some("href"),
                    b"displayname" if in_response => field = Some("displayname"),
                    b"getctag" if in_response => field = Some("getctag"),
                    _ => {}
                }
            }
            Ok(XmlEvent::Empty(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                if name == b"calendar" && in_resourcetype {
                    is_calendar = true;
                }
            }
            Ok(XmlEvent::Text(e)) => {
                if let Some(f) = field {
                    let s = e.unescape().map_err(|er| Error::Other(er.to_string()))?;
                    match f {
                        "href" => href.push_str(&s),
                        "displayname" => display_name.push_str(&s),
                        "getctag" => ctag.push_str(&s),
                        _ => {}
                    }
                }
            }
            Ok(XmlEvent::CData(e)) => {
                if let Some(f) = field {
                    let s = String::from_utf8_lossy(e.as_ref());
                    match f {
                        "href" => href.push_str(&s),
                        "displayname" => display_name.push_str(&s),
                        "getctag" => ctag.push_str(&s),
                        _ => {}
                    }
                }
            }
            Ok(XmlEvent::End(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                match name {
                    b"response" => {
                        if is_calendar && !href.is_empty() {
                            out.push(CalendarInfo {
                                href: href.trim().to_string(),
                                display_name: display_name.trim().to_string(),
                                ctag: if ctag.trim().is_empty() {
                                    None
                                } else {
                                    Some(ctag.trim().to_string())
                                },
                            });
                        }
                        in_response = false;
                        in_resourcetype = false;
                        field = None;
                    }
                    b"resourcetype" => in_resourcetype = false,
                    b"href" | b"displayname" | b"getctag" => field = None,
                    _ => {}
                }
            }
            Ok(XmlEvent::Eof) => break,
            Err(e) => return Err(Error::Other(format!("malformed multistatus XML: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    Ok(out)
}

fn parse_objects_multistatus(xml: &str) -> Result<Vec<CalendarObject>, Error> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut out = Vec::new();

    let mut in_response = false;
    let mut field: Option<&'static str> = None;

    let mut href = String::new();
    let mut etag = String::new();
    let mut ical = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                match name {
                    b"response" => {
                        in_response = true;
                        href.clear();
                        etag.clear();
                        ical.clear();
                    }
                    b"href" if in_response => field = Some("href"),
                    b"getetag" if in_response => field = Some("getetag"),
                    b"calendar-data" if in_response => field = Some("calendar-data"),
                    _ => {}
                }
            }
            Ok(XmlEvent::Text(e)) => {
                if let Some(f) = field {
                    let s = e.unescape().map_err(|er| Error::Other(er.to_string()))?;
                    match f {
                        "href" => href.push_str(&s),
                        "getetag" => etag.push_str(&s),
                        "calendar-data" => ical.push_str(&s),
                        _ => {}
                    }
                }
            }
            Ok(XmlEvent::CData(e)) => {
                if let Some(f) = field {
                    let s = String::from_utf8_lossy(e.as_ref());
                    match f {
                        "href" => href.push_str(&s),
                        "getetag" => etag.push_str(&s),
                        "calendar-data" => ical.push_str(&s),
                        _ => {}
                    }
                }
            }
            Ok(XmlEvent::End(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                match name {
                    b"response" => {
                        if !href.is_empty() && !ical.trim().is_empty() {
                            out.push(CalendarObject {
                                href: href.trim().to_string(),
                                etag: if etag.trim().is_empty() {
                                    None
                                } else {
                                    Some(etag.trim().to_string())
                                },
                                ical: ical.clone(),
                            });
                        }
                        in_response = false;
                        field = None;
                    }
                    b"href" | b"getetag" | b"calendar-data" => field = None,
                    _ => {}
                }
            }
            Ok(XmlEvent::Eof) => break,
            Err(e) => return Err(Error::Other(format!("malformed multistatus XML: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    Ok(out)
}

// ---- iCalendar helpers ----

/// Convert RFC 3339 (with offset or Z) to RFC 5545 UTC timestamp `YYYYMMDDTHHMMSSZ`.
pub fn to_ical_utc(input: &str) -> Result<String, String> {
    let dt = DateTime::parse_from_rfc3339(input.trim())
        .map_err(|_| format!("invalid ISO-8601 datetime with offset: {input}"))?;
    Ok(dt.with_timezone(&Utc).format("%Y%m%dT%H%M%SZ").to_string())
}

fn parse_ical_date(input: &str) -> Result<String, String> {
    let d = NaiveDate::parse_from_str(input.trim(), "%Y-%m-%d")
        .map_err(|_| format!("invalid YYYY-MM-DD date: {input}"))?;
    Ok(d.format("%Y%m%d").to_string())
}

fn format_ical_value_for_display(raw: &str, is_date: bool) -> String {
    let s = raw.trim();
    if is_date && s.len() == 8 {
        return format!("{}-{}-{}", &s[0..4], &s[4..6], &s[6..8]);
    }
    if s.len() == 16 && s.ends_with('Z') && &s[8..9] == "T" {
        return format!(
            "{}-{}-{}T{}:{}:{}Z",
            &s[0..4],
            &s[4..6],
            &s[6..8],
            &s[9..11],
            &s[11..13],
            &s[13..15]
        );
    }
    if s.len() == 15 && &s[8..9] == "T" {
        return format!(
            "{}-{}-{}T{}:{}:{}",
            &s[0..4],
            &s[4..6],
            &s[6..8],
            &s[9..11],
            &s[11..13],
            &s[13..15]
        );
    }
    s.to_string()
}

fn unfold_ical(raw: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.replace("\r\n", "\n").split('\n') {
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(&line[1..]);
            }
        } else if !line.is_empty() {
            lines.push(line.to_string());
        }
    }
    lines
}

fn escape_ical_text(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "")
        .replace(',', "\\,")
        .replace(';', "\\;")
}

fn unescape_ical_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn parse_vevents(ical: &str) -> Vec<ParsedEvent> {
    let mut events = Vec::new();
    let mut in_event = false;
    let mut in_alarm = false;
    let mut cur: Option<ParsedEvent> = None;

    for line in unfold_ical(ical) {
        let upper = line.to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" {
            in_event = true;
            in_alarm = false;
            cur = Some(ParsedEvent {
                uid: String::new(),
                summary: String::new(),
                start: String::new(),
                end: None,
                all_day: false,
                description: None,
                location: None,
                rrule: None,
                recurrence_id: None,
                status: None,
            });
            continue;
        }
        if upper == "END:VEVENT" {
            if let Some(ev) = cur.take() {
                if !ev.uid.is_empty() || !ev.summary.is_empty() {
                    events.push(ev);
                }
            }
            in_event = false;
            in_alarm = false;
            continue;
        }
        if !in_event {
            continue;
        }
        if upper == "BEGIN:VALARM" {
            in_alarm = true;
            continue;
        }
        if upper == "END:VALARM" {
            in_alarm = false;
            continue;
        }
        if in_alarm {
            continue;
        }

        let Some((lhs, val)) = line.split_once(':') else {
            continue;
        };
        let mut parts = lhs.split(';');
        let prop = parts.next().unwrap_or("").to_ascii_uppercase();
        let is_date = parts.any(|p| p.eq_ignore_ascii_case("VALUE=DATE"));

        if let Some(ev) = cur.as_mut() {
            match prop.as_str() {
                "UID" => ev.uid = val.trim().to_string(),
                "SUMMARY" => ev.summary = unescape_ical_text(val),
                "DTSTART" => {
                    ev.all_day = is_date || val.trim().len() == 8;
                    ev.start = format_ical_value_for_display(val, ev.all_day);
                }
                "DTEND" => {
                    let date_end = is_date || val.trim().len() == 8;
                    ev.end = Some(format_ical_value_for_display(val, date_end));
                }
                "DESCRIPTION" => ev.description = Some(unescape_ical_text(val)),
                "LOCATION" => ev.location = Some(unescape_ical_text(val)),
                "RRULE" => ev.rrule = Some(val.trim().to_string()),
                "RECURRENCE-ID" => {
                    ev.recurrence_id = Some(format_ical_value_for_display(val, is_date));
                }
                "STATUS" => ev.status = Some(val.trim().to_string()),
                _ => {}
            }
        }
    }

    events
}

pub fn build_vevent(ev: &NewEvent) -> Result<String, String> {
    if ev.summary.trim().is_empty() {
        return Err("summary must not be empty".into());
    }
    let dtstamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let (dtstart_line, dtend_line) = if ev.all_day {
        let s = parse_ical_date(&ev.start)?;
        let e = parse_ical_date(&ev.end)?;
        if e < s {
            return Err("end date must be on or after start date".into());
        }
        (
            format!("DTSTART;VALUE=DATE:{s}"),
            format!("DTEND;VALUE=DATE:{e}"),
        )
    } else {
        let s = to_ical_utc(&ev.start)?;
        let e = to_ical_utc(&ev.end)?;
        if e < s {
            return Err("end must be on or after start".into());
        }
        (format!("DTSTART:{s}"), format!("DTEND:{e}"))
    };

    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//NotionCal//MCP//EN".to_string(),
        "BEGIN:VEVENT".to_string(),
        format!("UID:{}", ev.uid),
        format!("DTSTAMP:{dtstamp}"),
        dtstart_line,
        dtend_line,
        format!("SUMMARY:{}", escape_ical_text(ev.summary.trim())),
    ];

    if let Some(desc) = ev.description.as_deref().filter(|s| !s.is_empty()) {
        lines.push(format!("DESCRIPTION:{}", escape_ical_text(desc)));
    }
    if let Some(loc) = ev.location.as_deref().filter(|s| !s.is_empty()) {
        lines.push(format!("LOCATION:{}", escape_ical_text(loc)));
    }
    if let Some(rrule) = ev.rrule.as_deref().filter(|s| !s.trim().is_empty()) {
        let rule = rrule.trim().strip_prefix("RRULE:").unwrap_or(rrule.trim());
        lines.push(format!("RRULE:{rule}"));
    }
    if let Some(mins) = ev.reminder_minutes {
        lines.push("BEGIN:VALARM".to_string());
        lines.push("ACTION:DISPLAY".to_string());
        lines.push(format!("TRIGGER:-PT{mins}M"));
        lines.push(format!(
            "DESCRIPTION:{}",
            escape_ical_text(ev.summary.trim())
        ));
        lines.push("END:VALARM".to_string());
    }

    lines.push("END:VEVENT".to_string());
    lines.push("END:VCALENDAR".to_string());
    Ok(format!("{}\r\n", lines.join("\r\n")))
}

/// Patch only the supplied fields of the first VEVENT, preserving all other lines.
pub fn patch_vevent(raw_ical: &str, patch: &EventPatch) -> Result<String, String> {
    let existing = parse_vevents(raw_ical)
        .into_iter()
        .next()
        .ok_or_else(|| "no VEVENT found in resource".to_string())?;
    let all_day = patch.all_day.unwrap_or(existing.all_day);

    let new_dtstart = match &patch.start {
        Some(s) if all_day => Some(format!("DTSTART;VALUE=DATE:{}", parse_ical_date(s)?)),
        Some(s) => Some(format!("DTSTART:{}", to_ical_utc(s)?)),
        None => None,
    };
    let new_dtend = match &patch.end {
        Some(e) if all_day => Some(format!("DTEND;VALUE=DATE:{}", parse_ical_date(e)?)),
        Some(e) => Some(format!("DTEND:{}", to_ical_utc(e)?)),
        None => None,
    };

    let mut out = Vec::new();
    let mut in_event = false;
    let mut in_alarm = false;
    let mut patched_first = false;
    let mut seen_summary = false;
    let mut seen_dtstart = false;
    let mut seen_dtend = false;
    let mut seen_desc = false;
    let mut seen_loc = false;
    let mut seen_rrule = false;

    for line in unfold_ical(raw_ical) {
        let upper = line.to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" && !patched_first {
            in_event = true;
            out.push(line);
            continue;
        }
        if upper == "END:VEVENT" && in_event {
            if !seen_summary {
                if let Some(s) = &patch.summary {
                    out.push(format!("SUMMARY:{}", escape_ical_text(s.trim())));
                }
            }
            if !seen_dtstart {
                if let Some(s) = &new_dtstart {
                    out.push(s.clone());
                }
            }
            if !seen_dtend {
                if let Some(e) = &new_dtend {
                    out.push(e.clone());
                }
            }
            if !seen_desc {
                if let Some(d) = patch.description.as_deref().filter(|s| !s.is_empty()) {
                    out.push(format!("DESCRIPTION:{}", escape_ical_text(d)));
                }
            }
            if !seen_loc {
                if let Some(l) = patch.location.as_deref().filter(|s| !s.is_empty()) {
                    out.push(format!("LOCATION:{}", escape_ical_text(l)));
                }
            }
            if !seen_rrule {
                if let Some(r) = patch.rrule.as_deref().filter(|s| !s.trim().is_empty()) {
                    let rule = r.trim().strip_prefix("RRULE:").unwrap_or(r.trim());
                    out.push(format!("RRULE:{rule}"));
                }
            }
            in_event = false;
            patched_first = true;
            out.push(line);
            continue;
        }
        if in_event && upper == "BEGIN:VALARM" {
            in_alarm = true;
            out.push(line);
            continue;
        }
        if in_event && upper == "END:VALARM" {
            in_alarm = false;
            out.push(line);
            continue;
        }

        if in_event && !in_alarm {
            if let Some((lhs, _)) = line.split_once(':') {
                let prop = lhs.split(';').next().unwrap_or("").to_ascii_uppercase();
                match prop.as_str() {
                    "SUMMARY" if patch.summary.is_some() => {
                        seen_summary = true;
                        out.push(format!(
                            "SUMMARY:{}",
                            escape_ical_text(patch.summary.as_deref().unwrap().trim())
                        ));
                        continue;
                    }
                    "DTSTART" if new_dtstart.is_some() => {
                        seen_dtstart = true;
                        out.push(new_dtstart.clone().unwrap());
                        continue;
                    }
                    "DTEND" if new_dtend.is_some() => {
                        seen_dtend = true;
                        out.push(new_dtend.clone().unwrap());
                        continue;
                    }
                    "DESCRIPTION" if patch.description.is_some() => {
                        seen_desc = true;
                        let d = patch.description.as_deref().unwrap();
                        if !d.is_empty() {
                            out.push(format!("DESCRIPTION:{}", escape_ical_text(d)));
                        }
                        continue;
                    }
                    "LOCATION" if patch.location.is_some() => {
                        seen_loc = true;
                        let l = patch.location.as_deref().unwrap();
                        if !l.is_empty() {
                            out.push(format!("LOCATION:{}", escape_ical_text(l)));
                        }
                        continue;
                    }
                    "RRULE" if patch.rrule.is_some() => {
                        seen_rrule = true;
                        let r = patch.rrule.as_deref().unwrap().trim();
                        if !r.is_empty() {
                            let rule = r.strip_prefix("RRULE:").unwrap_or(r);
                            out.push(format!("RRULE:{rule}"));
                        }
                        continue;
                    }
                    "DTSTAMP" => {
                        out.push(format!("DTSTAMP:{}", Utc::now().format("%Y%m%dT%H%M%SZ")));
                        continue;
                    }
                    _ => {}
                }
            }
        }
        out.push(line);
    }

    Ok(format!("{}\r\n", out.join("\r\n")))
}

fn parse_freebusy(raw: &str) -> Vec<BusyPeriod> {
    let mut periods = Vec::new();
    for line in unfold_ical(raw) {
        let Some((lhs, val)) = line.split_once(':') else {
            continue;
        };
        let prop = lhs.split(';').next().unwrap_or("");
        if !prop.eq_ignore_ascii_case("FREEBUSY") {
            continue;
        }
        for item in val.split(',') {
            if let Some((start, end)) = item.trim().split_once('/') {
                periods.push(BusyPeriod {
                    start: format_ical_value_for_display(start, false),
                    end: format_ical_value_for_display(end, false),
                });
            }
        }
    }
    periods
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_name_with_markup_characters_is_escaped() {
        assert_eq!(escape_xml("Q&A <work>"), "Q&amp;A &lt;work&gt;");
    }

    #[test]
    fn multistatus_calendar_list_skips_home_and_keeps_calendars() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:CS="http://calendarserver.org/ns/">
  <D:response>
    <D:href>/calendars/u1/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
  </D:response>
  <D:response>
    <D:href>/calendars/u1/work/</D:href>
    <D:propstat><D:prop>
      <D:resourcetype><D:collection/><C:calendar/></D:resourcetype>
      <D:displayname>Q&amp;A</D:displayname>
      <CS:getctag>&quot;7&quot;</CS:getctag>
    </D:prop></D:propstat>
  </D:response>
</D:multistatus>"#;

        let got = parse_calendars_multistatus(xml).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].href, "/calendars/u1/work/");
        assert_eq!(got[0].display_name, "Q&A");
        assert_eq!(got[0].ctag.as_deref(), Some("\"7\""));
    }

    #[test]
    fn multistatus_objects_preserve_quoted_etags() {
        let xml = r#"<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:response>
    <D:href>/calendars/u1/work/a.ics</D:href>
    <D:propstat><D:prop>
      <D:getetag>&quot;abc123&quot;</D:getetag>
      <C:calendar-data>BEGIN:VCALENDAR&#13;&#10;BEGIN:VEVENT&#13;&#10;UID:a&#13;&#10;SUMMARY:Hi&#13;&#10;END:VEVENT&#13;&#10;END:VCALENDAR</C:calendar-data>
    </D:prop></D:propstat>
  </D:response>
</D:multistatus>"#;

        let got = parse_objects_multistatus(xml).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].etag.as_deref(), Some("\"abc123\""));
        assert!(got[0].ical.contains("SUMMARY:Hi"));
    }

    #[test]
    fn build_and_patch_vevent_preserves_unknown_properties() {
        let ical = build_vevent(&NewEvent {
            uid: "ev-1".into(),
            summary: "Standup".into(),
            start: "2026-12-20T09:00:00+07:00".into(),
            end: "2026-12-20T09:30:00+07:00".into(),
            all_day: false,
            description: Some("Line 1\nLine 2".into()),
            location: Some("HCMC".into()),
            rrule: Some("FREQ=DAILY;COUNT=2".into()),
            reminder_minutes: Some(15),
        })
        .unwrap();

        assert!(ical.contains("DTSTART:20261220T020000Z"));
        assert!(ical.contains("TRIGGER:-PT15M"));

        let patched = patch_vevent(
            &ical,
            &EventPatch {
                summary: Some("Standup 2".into()),
                location: Some("Saigon".into()),
                ..Default::default()
            },
        )
        .unwrap();

        assert!(patched.contains("SUMMARY:Standup 2"));
        assert!(patched.contains("LOCATION:Saigon"));
        assert!(
            patched.contains("TRIGGER:-PT15M"),
            "VALARM must survive patch"
        );
        assert!(patched.contains("RRULE:FREQ=DAILY;COUNT=2"));

        let parsed = parse_vevents(&patched);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].summary, "Standup 2");
        assert_eq!(parsed[0].location.as_deref(), Some("Saigon"));
        assert_eq!(parsed[0].description.as_deref(), Some("Line 1\nLine 2"));
    }

    #[test]
    fn freebusy_periods_parse_to_iso_utc() {
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VFREEBUSY\r\nFREEBUSY;FBTYPE=BUSY:20261220T090000Z/20261220T100000Z,20261220T140000Z/20261220T150000Z\r\nEND:VFREEBUSY\r\nEND:VCALENDAR\r\n";
        let got = parse_freebusy(raw);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].start, "2026-12-20T09:00:00Z");
        assert_eq!(got[1].end, "2026-12-20T15:00:00Z");
    }
}
