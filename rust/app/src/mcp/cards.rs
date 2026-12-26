//! Cards for chat apps that show MCP Apps (ADR-165). A reading tool names a page,
//! the page calls `load_card`, and this module draws that tool's own answer as
//! A2UI 1.0 messages. A card shows only what the same tool tells the model.
//! `rust/app/card/main.js` says what a button's event does.
use super::{Decoded, SESSION_DEPTH, Tool, json as python, string, validation};
use crate::{
    domain::{DomainError, upload_url},
    page::label,
    settings::boolean,
};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub(super) const LOAD: &str = "load_card";
const SCREENS: [&str; 6] = [
    "get_leave_balance",
    "open_leave_form",
    "preview_leave_request",
    "list_my_leave_requests",
    "list_payslips",
    "list_pending_team_leave",
];
/// Built from `rust/app/card` with `npm run build`. CI checks that it is current.
const PAGE: &str = include_str!("card.html");
/// A chat app keeps a page by its address, so a changed page needs a new address.
static VERSION: LazyLock<String> =
    LazyLock::new(|| format!("{:08x}", crc32fast::hash(PAGE.as_bytes())));
const CATALOG: &str = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

/// Puts the page's version into the addresses in the embedded tool list.
pub(super) fn addresses(tools: &str) -> String {
    tools.replace("{card}", &VERSION)
}

/// The `resources/read` result for a card's page. An address from an older tool list
/// gets today's page.
pub(super) fn page(uri: &str) -> Option<String> {
    let name = uri.strip_prefix("ui://teamstead/")?.strip_suffix(".html")?;
    let screen = name.rsplit_once('-')?.0;
    SCREENS.contains(&screen).then(|| {
        json!({"contents": [{
            "uri": uri,
            "mimeType": "text/html;profile=mcp-app",
            "text": PAGE.replacen("{screen}", screen, 1),
            "_meta": {"ui": {"prefersBorder": true}},
        }]})
        .to_string()
    })
}

/// What a page asks for: the tool whose answer to draw, and that tool's arguments.
pub struct Card {
    screen: String,
    args: Value,
}

impl Card {
    pub(super) fn request(args: Option<Decoded>) -> Result<(Tool, Self), String> {
        let is = |key: &[u32], name: &str| key.iter().copied().eq(name.chars().map(u32::from));
        let allowed = |key: &[u32]| is(key, "screen") || is(key, "arguments");
        let (screen, args) = args
            .filter(|a| a.items().is_some_and(|mut i| i.all(|(k, _)| allowed(k))))
            .and_then(|a| Some((a.get("screen").and_then(string)?, a.get("arguments"))))
            .filter(|(screen, _)| SCREENS.contains(&screen.as_str()))
            .ok_or("400: Unknown card.")?;
        // The page repeats the arguments that the chat app reports, and a chat app can add some:
        // ChatGPT names the account (link_id) when a person has connected two (ADR-167).
        let known = validation::known_tool(&screen)
            .and_then(|tool| tool["inputSchema"]["properties"].as_object());
        let args = args
            .filter(|v| !v.is_null())
            .map(|v| v.retain(|key| known.is_some_and(|k| k.keys().any(|name| is(key, name)))));
        let values = args
            .as_ref()
            .and_then(|v| python::response(v, SESSION_DEPTH).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut tool = validation::tool(&screen, args)?;
        if let Tool::Preview {
            leave_type,
            start,
            end,
            ..
        } = &mut tool
        {
            if leave_type.is_empty() {
                return Err("400: Choose the leave type.".into());
            }
            if start.is_empty() {
                return Err("400: Choose the first day.".into());
            }
            if end.is_empty() {
                end.clone_from(start);
            }
        }
        Ok((
            tool,
            Self {
                screen,
                args: values,
            },
        ))
    }

    pub fn draw(
        &self,
        answer: Result<String, DomainError>,
        base: &str,
    ) -> Result<String, DomainError> {
        let answer: Value = serde_json::from_str(&answer?).map_err(|_| DomainError::Database)?;
        let mut card = Drawing::default();
        let rows = match self.screen.as_str() {
            "get_leave_balance" => card.balance(&answer),
            "open_leave_form" => card.form(&answer, &self.args),
            "preview_leave_request" => card.preview(&answer),
            "list_my_leave_requests" => card.requests(&answer, get(&self.args, "status"), base),
            "list_payslips" => card.payslips(&answer),
            _ => card.team(&answer),
        };
        Ok(card.finish(rows))
    }
}

fn get<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

/// Text that a person typed, as Markdown that shows it as typed.
fn typed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for c in word.chars() {
            if c.is_ascii_punctuation() {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out
}

fn number(value: &Value, key: &str) -> String {
    let text = get(value, key);
    text.parse::<Decimal>()
        .map_or_else(|_| text.into(), |n| n.normalize().to_string())
}

fn days(value: &Value, key: &str) -> String {
    let n = number(value, key);
    let unit = if n == "1" { "day" } else { "days" };
    format!("{n}\u{a0}{unit}") // never "2" and "days" on two lines
}

fn date(value: &Value, key: &str, format: &str) -> String {
    let text = get(value, key);
    text.parse::<NaiveDate>()
        .map_or_else(|_| text.into(), |d| d.format(format).to_string())
}

fn dates(value: &Value) -> String {
    let [start, end] = ["start_date", "end_date"].map(|key| get(value, key));
    let same_month = start.get(..7) == end.get(..7);
    let last = date(value, "end_date", "%-d %b %Y");
    if start == end {
        date(value, "start_date", "%a %-d %b %Y")
    } else if same_month {
        format!("{}–{last}", date(value, "start_date", "%-d"))
    } else {
        format!("{} – {last}", date(value, "start_date", "%-d %b"))
    }
}

/// The dates and their working days, such as "3–5 Mar 2027 · 3 days".
fn when(value: &Value) -> String {
    format!("{} · {}", dates(value), days(value, "working_days"))
}

/// The event context that draws another card.
fn to(screen: &str, year: &Value) -> Value {
    json!({"screen": screen, "year": year})
}

/// A2UI wants a flat list of components that name their children.
#[derive(Default)]
struct Drawing {
    parts: Vec<Value>,
    /// Parts that a button swaps in without asking the server.
    views: Vec<Value>,
    form: Value,
}

impl Drawing {
    fn add(&mut self, component: &str, mut fields: Value) -> String {
        let id = format!("c{}", self.parts.len());
        fields["id"] = json!(id);
        fields["component"] = json!(component);
        self.parts.push(fields);
        id
    }

    fn text(&mut self, markdown: &str) -> String {
        self.add("Text", json!({"text": markdown}))
    }

    fn small(&mut self, text: &str) -> String {
        self.add("Text", json!({"text": text, "variant": "caption"}))
    }

    fn line(&mut self) -> String {
        self.add("Divider", json!({}))
    }

    fn row(&mut self, children: &[String], justify: &str) -> String {
        self.add(
            "Row",
            json!({"children": children, "align": "center", "justify": justify}),
        )
    }

    fn field(&mut self, component: &str, label: &str, path: &str, mut more: Value) -> String {
        more["label"] = json!(label);
        more["value"] = json!({"@path": path});
        self.add(component, more)
    }

    /// `about` tells a screen reader which row a repeated button belongs to.
    fn button(&mut self, label: &str, about: &str, event: &str, context: Value) -> String {
        let child = self.text(label);
        let mut fields =
            json!({"child": child, "action": {"event": {"name": event, "context": context}}});
        if !about.is_empty() {
            fields["accessibility"] = json!({"label": format!("{label}: {about}")});
        }
        self.add("Button", fields)
    }

    fn main_button(&mut self, label: &str, about: &str, event: &str, context: Value) -> String {
        let id = self.button(label, about, event, context);
        if let Some(button) = self.parts.last_mut() {
            button["variant"] = json!("primary");
        }
        id
    }

    /// A title with a detail below it, and a short answer on the right.
    fn item(&mut self, title: &str, detail: &str, answer: &str) -> String {
        let left = self.text(&format!("**{}**\n{detail}", typed(title)));
        if let Some(text) = self.parts.last_mut() {
            text["weight"] = json!(1);
        }
        let right = self.text(answer);
        self.row(&[left, right], "spaceBetween")
    }

    /// A group of buttons, and the questions that its buttons swap in.
    fn group(&mut self, children: &[String]) -> (String, usize) {
        let id = self.add("Column", json!({"children": children}));
        let part = self.parts.last().cloned().unwrap_or_default();
        self.views.push(part);
        (id, self.views.len() - 1)
    }

    fn question(&mut self, group: &str, question: &str, children: &[String]) {
        self.views.push(json!({
            "id": group,
            "component": "Column",
            "accessibility": {"label": question},
            "children": children,
        }));
    }

    fn finish(mut self, rows: Vec<String>) -> String {
        self.add("Column", json!({"children": rows}));
        if let Some(root) = self.parts.last_mut() {
            root["id"] = json!("root");
        }
        let mut messages = vec![
            json!({"version": "1.0", "deleteSurface": {"surfaceId": "card"}}),
            json!({"version": "1.0", "createSurface": {"surfaceId": "card", "catalogId": CATALOG}}),
        ];
        if !self.form.is_null() {
            messages.push(json!({"version": "1.0", "updateDataModel":
                {"surfaceId": "card", "path": "/", "value": {"form": self.form}}}));
        }
        messages.push(json!({"version": "1.0", "updateComponents":
            {"surfaceId": "card", "components": self.parts}}));
        json!({"messages": messages, "views": self.views}).to_string()
    }

    fn balance(&mut self, answer: &Value) -> Vec<String> {
        let year = &answer["year"];
        let mut rows = vec![self.text(&format!("## Leave left in {year}"))];
        let balances = list(answer, "balances");
        for b in balances {
            let mut parts = vec![format!("{} in total", number(b, "entitled_days"))];
            for (key, word) in [("used_days", "used"), ("held_days", "waiting")] {
                let n = number(b, key);
                if n != "0" {
                    parts.push(format!("{n} {word}"));
                }
            }
            let left = format!("**{}**", days(b, "remaining_days"));
            rows.push(self.line());
            rows.push(self.item(get(b, "leave_type"), &parts.join(" · "), &left));
        }
        if balances.is_empty() {
            rows.push(self.no_balances(year));
        }
        let mut buttons = vec![];
        if !balances.is_empty() {
            let form = to("open_leave_form", year);
            buttons.push(self.main_button("Request leave", "", LOAD, form));
        }
        let requests = to("list_my_leave_requests", year);
        buttons.push(self.button("My requests", "", LOAD, requests));
        rows.push(self.line());
        rows.push(self.row(&buttons, "start"));
        rows
    }

    fn no_balances(&mut self, year: &Value) -> String {
        self.text(&format!("HR has not set up leave balances for {year} yet."))
    }

    fn form(&mut self, answer: &Value, given: &Value) -> Vec<String> {
        let mut rows = vec![self.text("## Request leave")];
        let balances = list(answer, "balances");
        if balances.is_empty() {
            rows.push(self.no_balances(&answer["year"]));
            return rows;
        }
        let code = |b: &Value| b["leave_type_code"].clone();
        let name = get(given, "leave_type").trim();
        let named = |b: &&Value| {
            ["leave_type_code", "leave_type"]
                .iter()
                .any(|key| get(b, key).eq_ignore_ascii_case(name))
        };
        // Nobody should ask for the wrong type unseen, so a name that fits none selects none.
        let chosen = if name.is_empty() {
            balances.first()
        } else {
            balances.iter().find(named)
        };
        let day = |key: &str| {
            let day = get(given, key).parse::<NaiveDate>();
            day.map_or_else(|_| String::new(), |d| d.to_string())
        };
        let half_day = boolean(given["half_day"].to_string().trim_matches('"'));
        let options: Vec<Value> = balances
            .iter()
            .map(|b| {
                let label = format!(
                    "{} · {} left",
                    get(b, "leave_type"),
                    number(b, "remaining_days")
                );
                json!({"label": label, "value": code(b)})
            })
            .collect();
        self.form = json!({
            "leave_type": [chosen.map_or_else(|| json!(""), code)],
            "start_date": day("start_date"),
            "end_date": day("end_date"),
            "half_day": half_day == Some(true),
        });
        let kind =
            json!({"variant": "mutuallyExclusive", "displayStyle": "chips", "options": options});
        rows.push(self.field("ChoicePicker", "Leave type", "/form/leave_type", kind));
        let day = json!({"enableDate": true, "weight": 1});
        let first = self.field(
            "DateTimeInput",
            "First day",
            "/form/start_date",
            day.clone(),
        );
        let last = self.field("DateTimeInput", "Last day", "/form/end_date", day);
        rows.push(self.row(&[first, last], "start"));
        rows.push(self.small("For one day, leave the last day empty."));
        rows.push(self.field("CheckBox", "Half day", "/form/half_day", json!({})));
        let check = self.main_button(
            "Check days and balance",
            "",
            LOAD,
            json!({
                "screen": "preview_leave_request",
                "leave_type": {"@path": "/form/leave_type/0"},
                "start_date": {"@path": "/form/start_date"},
                "end_date": {"@path": "/form/end_date"},
                "half_day": {"@path": "/form/half_day"},
            }),
        );
        rows.push(self.row(&[check], "start"));
        rows
    }

    fn preview(&mut self, answer: &Value) -> Vec<String> {
        let half = answer["half_day"] == true;
        let away = answer["teammate_overlap_count"].as_i64().unwrap_or(0);
        let facts = [
            ("Leave type", typed(get(answer, "leave_type"))),
            (
                "Dates",
                format!("{}{}", dates(answer), if half { ", half day" } else { "" }),
            ),
            ("Working days", number(answer, "working_days")),
            (
                "Balance",
                format!(
                    "{} → {}",
                    number(answer, "remaining_balance_before"),
                    days(answer, "remaining_balance_after")
                ),
            ),
            (
                "Teammates away",
                if away == 0 {
                    "None".into()
                } else {
                    away.to_string()
                },
            ),
            (
                "Supporting document",
                if answer["requires_document"] == true {
                    "Needed. Upload it after you submit.".into()
                } else {
                    "Not needed".into()
                },
            ),
        ];
        let mut rows = vec![self.text("## Check your request")];
        for (name, value) in facts {
            let pair = [self.small(name), self.text(&value)];
            rows.push(self.row(&pair, "spaceBetween"));
        }
        self.form = json!({"reason": ""});
        rows.push(self.field("TextField", "Reason (optional)", "/form/reason", json!({})));
        let year = get(answer, "start_date")
            .parse::<NaiveDate>()
            .map_or(Value::Null, |d| json!(d.year()));
        let submit = self.main_button(
            "Submit request",
            "",
            "submit_leave_request",
            json!({
                "preview_id": answer["preview_id"],
                "reason": {"@path": "/form/reason"},
                "_say": "Request sent.",
                "_screen": "list_my_leave_requests",
                "_year": year,
            }),
        );
        let mut again = to("open_leave_form", &year);
        for key in ["leave_type", "start_date", "end_date", "half_day"] {
            again[key] = answer[key].clone();
        }
        let change = self.button("Change", "", LOAD, again);
        rows.push(self.row(&[submit, change], "start"));
        rows
    }

    fn requests(&mut self, answer: &Value, filter: &str, base: &str) -> Vec<String> {
        let year = &answer["year"];
        let mut title = format!("## My leave in {year}");
        if !filter.is_empty() {
            title.push_str(&format!(" · {}", typed(label(filter))));
        }
        let mut rows = vec![self.text(&title)];
        let requests = list(answer, "requests");
        if requests.is_empty() {
            rows.push(self.text("No requests here."));
        }
        for r in requests {
            let id = &r["request_id"];
            let about = format!("{}, {}", get(r, "leave_type"), dates(r));
            rows.push(self.line());
            rows.push(self.item(get(r, "leave_type"), &when(r), label(get(r, "status"))));
            let note = get(r, "decision_note");
            if !note.is_empty() {
                rows.push(self.small(&format!("Note: {note}")));
            }
            if !get(r, "status").starts_with("PENDING") {
                continue;
            }
            let mut buttons = vec![];
            if get(r, "document_status") == "MISSING"
                && let Ok(id) = get(r, "request_id").parse()
            {
                let link = json!({"url": upload_url(base, id)});
                buttons.push(self.button("Upload document", &about, "open_link", link));
            }
            // The group's first view is the group itself. Its question comes next.
            let ask = json!({"view": self.views.len() + 1});
            buttons.push(self.button("Cancel request", &about, "show", ask));
            let buttons = self.row(&buttons, "start");
            let (group, original) = self.group(&[buttons]);
            let question = "Cancel this request?";
            let text = self.text(question);
            let yes = self.main_button(
                "Yes, cancel it",
                &about,
                "cancel_leave_request",
                json!({
                    "request_id": id,
                    "_say": "Your request is cancelled.",
                    "_screen": "list_my_leave_requests",
                    "_year": year,
                }),
            );
            let keep = self.button("Keep it", &about, "show", json!({"view": original}));
            let answers = self.row(&[yes, keep], "start");
            self.question(&group, question, &[text, answers]);
            rows.push(group);
        }
        rows
    }

    fn payslips(&mut self, answer: &Value) -> Vec<String> {
        let year = &answer["year"];
        let mut rows = vec![self.text(&format!("## Payslips {year}"))];
        let payslips = list(answer, "payslips");
        if payslips.is_empty() {
            rows.push(self.text("No payslips here."));
        }
        for p in payslips {
            let period = get(p, "period_id");
            let month = format!("{period}-01")
                .parse::<NaiveDate>()
                .map_or_else(|_| period.into(), |d| d.format("%B %Y").to_string());
            let paid = format!("Paid {}", date(p, "pay_date", "%-d %b %Y"));
            let link = json!({"url": p["download_url"]});
            let open = self.button("Open", &month, "open_link", link);
            let left = self.text(&format!("**{}**\n{paid}", typed(&month)));
            rows.push(self.line());
            rows.push(self.row(&[left, open], "spaceBetween"));
        }
        rows.push(self.line());
        rows.push(self.small(
            "Opens in your browser after company sign-in. Amounts never appear in the chat.",
        ));
        rows
    }

    fn team(&mut self, answer: &Value) -> Vec<String> {
        let mut rows = vec![self.text("## Leave waiting for you")];
        let requests = list(answer, "requests");
        if requests.is_empty() {
            rows.push(self.text("Nothing is waiting."));
        }
        let mut notes = vec![];
        for (n, r) in requests.iter().enumerate() {
            let id = &r["request_id"];
            let name = get(r, "employee_name");
            let about = format!("{name}, {}", dates(r));
            let detail = format!("{} · {}", typed(get(r, "leave_type")), when(r));
            let away = match r["teammate_overlap_count"].as_i64().unwrap_or(0) {
                0 => "Nobody else away".into(),
                1 => "1 other away".into(),
                n => format!("{n} others away"),
            };
            rows.push(self.line());
            rows.push(self.item(name, &detail, &away));
            notes.push("");
            if get(r, "status") == "PENDING_DOCUMENT" {
                rows.push(self.small(label("PENDING_DOCUMENT")));
                continue;
            }
            let first = self.views.len();
            let approve = json!({"view": first + 1});
            let reject = json!({"view": first + 2});
            let approve = self.main_button("Approve", &about, "show", approve);
            let reject = self.button("Reject", &about, "show", reject);
            let buttons = self.row(&[approve, reject], "start");
            let (group, original) = self.group(&[buttons]);
            let after = |say: &str| json!({"request_id": id, "_say": say, "_screen": "list_pending_team_leave"});

            let question = format!("Approve {} for {name}?", days(r, "working_days"));
            let text = self.text(&typed(&question));
            let yes = self.main_button(
                "Yes, approve",
                &about,
                "approve_leave_request",
                after("Approved."),
            );
            let back = self.button("Back", &about, "show", json!({"view": original}));
            let answers = self.row(&[yes, back], "start");
            self.question(&group, &question, &[text, answers]);

            let path = format!("/form/{n}");
            let label = format!("Reason, sent to {name}");
            let reason = self.field("TextField", &label, &path, json!({}));
            let mut context = after("Rejected.");
            context["rejection_reason"] = json!({"@path": path});
            let yes = self.main_button("Reject request", &about, "reject_leave_request", context);
            let back = self.button("Back", &about, "show", json!({"view": original}));
            let answers = self.row(&[yes, back], "start");
            let question = format!("Reject the request from {name}?");
            self.question(&group, &question, &[reason, answers]);
            rows.push(group);
        }
        self.form = json!(notes);
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Reply, TOOLS, post};
    use super::*;
    use crate::settings::DEFAULT_TIME_ZONE;
    use std::collections::HashSet;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn ask(method: &str, params: Value) -> Reply {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        post(message.to_string().as_bytes(), None, DEFAULT_TIME_ZONE)
    }

    fn call(arguments: Value) -> Reply {
        ask("tools/call", json!({"name": LOAD, "arguments": arguments}))
    }

    /// Draws `answer`, and checks what the renderer needs: known children and views.
    fn draw(screen: &str, args: Value, answer: Value) -> Result<Value, Box<dyn std::error::Error>> {
        let Reply::Invoke {
            card: Some(card), ..
        } = call(json!({"screen": screen, "arguments": args}))
        else {
            return Err(screen.into());
        };
        let drawn = card
            .draw(Ok(answer.to_string()), "https://hr.example.test/")
            .map_err(|e| e.message().to_owned())?;
        let drawn: Value = serde_json::from_str(&drawn)?;
        let parts = parts(&drawn);
        let ids: HashSet<&str> = parts.iter().map(|p| get(p, "id")).collect();
        assert_eq!(ids.len(), parts.len(), "{screen}: repeated id");
        assert!(ids.contains("root"), "{screen}");
        let views = list(&drawn, "views");
        for part in parts.iter().chain(views) {
            let children = list(part, "children").iter().chain(part.get("child"));
            for child in children {
                assert!(ids.contains(child.as_str().unwrap_or("")), "{part}");
            }
            let event = &part["action"]["event"];
            if event["name"] == "show" {
                let view = event["context"]["view"].as_u64().ok_or("view")?;
                assert!(views.get(usize::try_from(view)?).is_some(), "{part}");
            }
        }
        Ok(drawn)
    }

    fn parts(drawn: &Value) -> &[Value] {
        let last = list(drawn, "messages").last().unwrap_or(&Value::Null);
        list(&last["updateComponents"], "components")
    }

    fn texts(drawn: &Value) -> String {
        let texts: Vec<_> = parts(drawn).iter().map(|p| get(p, "text")).collect();
        texts.join("|")
    }

    fn events<'a>(drawn: &'a Value, name: &str) -> Vec<&'a Value> {
        let events = parts(drawn).iter().map(|p| &p["action"]["event"]);
        events
            .filter(|e| e["name"] == name)
            .map(|e| &e["context"])
            .collect()
    }

    fn leave(status: &str, more: Value) -> Value {
        let mut request = json!({"request_id": "7b0f7a52-0c1d-4a5e-9f61-2a4d1c7e1001",
            "leave_type": "Annual", "start_date": "2027-03-03", "end_date": "2027-03-05",
            "half_day": false, "working_days": "3.0", "status": status, "document_status": null});
        for (key, value) in more.as_object().into_iter().flatten() {
            request[key] = value.clone();
        }
        request
    }

    #[test]
    fn every_card_has_a_page() -> TestResult {
        let listed: Value = serde_json::from_str(&addresses(TOOLS))?;
        let mut screens = vec![];
        for tool in list(&listed, "tools") {
            let Some(uri) = tool["_meta"]["ui"]["resourceUri"].as_str() else {
                continue;
            };
            screens.push(get(tool, "name"));
            let Reply::Event(page) = ask("resources/read", json!({"uri": uri})) else {
                return Err(uri.into());
            };
            let page: Value =
                serde_json::from_str(page.trim_start_matches("event: message\r\ndata: "))?;
            let page = &page["result"]["contents"][0];
            assert_eq!(page["uri"], uri);
            let body = format!("<body data-screen=\"{}\" hidden>", get(tool, "name"));
            assert!(get(page, "text").contains(&body), "{uri}");
        }
        assert_eq!(screens, SCREENS);
        let load = list(&listed, "tools").last().ok_or("no tools")?;
        assert_eq!(load["name"], LOAD);
        assert_eq!(load["_meta"]["ui"]["visibility"], json!(["app"]));
        assert_eq!(
            load["inputSchema"]["properties"]["screen"]["enum"],
            json!(SCREENS)
        );
        assert!(
            page("ui://teamstead/list_payslips-0.html").is_some(),
            "an older list"
        );
        for uri in [
            "ui://teamstead/submit_leave_request-0.html",
            "ui://teamstead/list_payslips.html",
            "ui://other/list_payslips-0.html",
        ] {
            assert!(page(uri).is_none(), "{uri}");
        }
        Ok(())
    }

    #[test]
    fn a_card_only_reads() {
        for (arguments, answer) in [
            (json!({}), "400: Unknown card."),
            (
                json!({"screen": "approve_leave_request"}),
                "400: Unknown card.",
            ),
            (json!({"screen": LOAD}), "400: Unknown card."),
            (
                json!({"screen": "list_pending_team_leave", "employee_id": "x"}),
                "400: Unknown card.",
            ),
            (
                json!({"screen": "list_payslips"}),
                "Missing required argument",
            ),
            (
                json!({"screen": "preview_leave_request",
                    "arguments": {"leave_type": "ANNUAL", "start_date": "", "end_date": ""}}),
                "400: Choose the first day.",
            ),
            (
                json!({"screen": "preview_leave_request",
                    "arguments": {"leave_type": "", "start_date": "2027-03-03", "end_date": ""}}),
                "400: Choose the leave type.",
            ),
        ] {
            let Reply::Event(event) = call(arguments.clone()) else {
                panic!("{arguments}");
            };
            assert!(
                event.contains(answer) && event.contains(r#""isError":true"#),
                "{event}"
            );
        }
    }

    #[test]
    fn a_chat_app_can_add_an_argument() {
        let Reply::Invoke {
            card: Some(card), ..
        } = call(json!({"screen": "list_my_leave_requests",
            "arguments": {"year": 2027, "status": "APPROVED", "link_id": "link_1"}}))
        else {
            panic!("no card");
        };
        assert_eq!(card.args, json!({"year": 2027, "status": "APPROVED"}));
    }

    #[test]
    fn one_day_needs_no_last_day() {
        let form = json!({"leave_type": "ANNUAL", "start_date": "2027-03-03", "end_date": ""});
        let reply = call(json!({"screen": "preview_leave_request", "arguments": form}));
        let Reply::Invoke {
            tool: Tool::Preview { start, end, .. },
            ..
        } = reply
        else {
            panic!("not a preview");
        };
        assert_eq!((start.as_str(), end.as_str()), ("2027-03-03", "2027-03-03"));
    }

    #[test]
    fn balance_and_form() -> TestResult {
        let answer = json!({"year": 2027, "balances": [
            {"leave_type_code": "ANNUAL", "leave_type": "Annual", "entitled_days": "18.0",
                "used_days": "2.5", "held_days": "0.0", "remaining_days": "15.5"},
            {"leave_type_code": "SICK", "leave_type": "Sick", "entitled_days": "14.0",
                "used_days": "0.0", "held_days": "13.0", "remaining_days": "1.0"}]});
        let card = draw("get_leave_balance", json!({"year": 2027}), answer.clone())?;
        let text = texts(&card);
        for part in [
            "## Leave left in 2027",
            "**Annual**\n18 in total · 2.5 used",
            "**15.5\u{a0}days**",
            "**Sick**\n14 in total · 13 waiting",
            "**1\u{a0}day**",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        assert_eq!(events(&card, LOAD).len(), 2);

        let given = json!({"year": 2027, "leave_type": "sick", "start_date": "2027-03-03", "half_day": true});
        let card = draw("open_leave_form", given, answer.clone())?;
        let form = &card["messages"][2]["updateDataModel"]["value"]["form"];
        let expected = json!({"leave_type": ["SICK"], "start_date": "2027-03-03", "end_date": "", "half_day": true});
        assert_eq!(form, &expected);

        let given = json!({"year": 2027, "leave_type": "medical", "start_date": "soon",
            "end_date": "2027-3-5", "half_day": "true"});
        let card = draw("open_leave_form", given, answer)?;
        let form = &card["messages"][2]["updateDataModel"]["value"]["form"];
        let expected = json!({"leave_type": [""], "start_date": "", "end_date": "2027-03-05", "half_day": true});
        assert_eq!(form, &expected, "values that fit nothing");

        for screen in ["get_leave_balance", "open_leave_form"] {
            let card = draw(
                screen,
                json!({"year": 2028}),
                json!({"year": 2028, "balances": []}),
            )?;
            assert!(texts(&card).contains("HR has not set up leave balances for 2028 yet."));
            assert!(!texts(&card).contains("|Request leave"), "{screen}");
        }
        Ok(())
    }

    #[test]
    fn preview_submits_itself() -> TestResult {
        let answer = leave(
            "",
            json!({"preview_id": "p", "end_date": "2027-04-01", "remaining_balance_before": "18.0",
                "remaining_balance_after": "15.0", "requires_document": true, "teammate_overlap_count": 2}),
        );
        let args =
            json!({"leave_type": "ANNUAL", "start_date": "2027-03-03", "end_date": "2027-04-01"});
        let card = draw("preview_leave_request", args, answer)?;
        for part in [
            "|3 Mar – 1 Apr 2027|",
            "|18 → 15\u{a0}days|",
            "|2|",
            "|Needed. ",
        ] {
            assert!(texts(&card).contains(part), "{part}");
        }
        let submit = events(&card, "submit_leave_request")[0];
        assert_eq!(submit["preview_id"], "p");
        assert_eq!(submit["_year"], 2027);
        assert_eq!(events(&card, LOAD)[0]["start_date"], "2027-03-03");
        Ok(())
    }

    #[test]
    fn own_requests_ask_before_a_cancellation() -> TestResult {
        let note = "**Not** <b>now</b>\n## sorry";
        let answer = json!({"year": 2027, "requests": [
            leave("PENDING_DOCUMENT", json!({"document_status": "MISSING"})),
            leave("REJECTED", json!({"decision_note": note, "end_date": "2027-03-03", "working_days": "1.0"})),
        ]});
        let args = json!({"year": 2027, "status": null});
        let card = draw("list_my_leave_requests", args, answer)?;
        let text = texts(&card);
        assert!(text.contains("**Annual**\n3–5 Mar 2027 · 3\u{a0}days|Waiting for document"));
        assert!(
            text.contains("Wed 3 Mar 2027 · 1\u{a0}day|Rejected"),
            "{text}"
        );
        let note = format!("Note: {note}");
        let note = parts(&card).iter().find(|p| p["text"] == note);
        // A caption is plain text to A2UI, so the note needs no escapes.
        assert_eq!(note.ok_or("note")?["variant"], "caption");
        let link = "https://hr.example.test/leave/7b0f7a52-0c1d-4a5e-9f61-2a4d1c7e1001/document";
        assert_eq!(events(&card, "open_link"), [&json!({"url": link})]);
        // Only the pending request has buttons, and the first press asks.
        assert_eq!(events(&card, "cancel_leave_request").len(), 1);
        assert_eq!(
            list(&card, "views")[1]["accessibility"]["label"],
            "Cancel this request?"
        );

        let only = json!({"year": 2027, "status": "APPROVED"});
        let card = draw(
            "list_my_leave_requests",
            only,
            json!({"year": 2027, "requests": []}),
        )?;
        assert_eq!(
            texts(&card),
            "## My leave in 2027 · Approved|No requests here.|"
        );
        Ok(())
    }

    #[test]
    fn team_requests_ask_before_a_decision() -> TestResult {
        let answer = json!({"requests": [
            leave("PENDING_DOCUMENT", json!({"employee_name": "Ann", "teammate_overlap_count": 0})),
            leave("PENDING_APPROVAL", json!({"employee_name": "*Bo* [x](y)", "teammate_overlap_count": 1})),
        ]});
        let card = draw("list_pending_team_leave", json!({}), answer)?;
        let text = texts(&card);
        assert!(text.contains(r"**\*Bo\* \[x\]\(y\)**"), "{text}");
        assert!(text.contains("|Nobody else away|") && text.contains("|1 other away|"));
        // A request that waits for its document cannot be approved.
        assert_eq!(events(&card, "approve_leave_request").len(), 1);
        let reject = events(&card, "reject_leave_request")[0];
        assert_eq!(reject["rejection_reason"], json!({"@path": "/form/1"}));
        Ok(())
    }

    #[test]
    fn payslips_open_in_the_browser() -> TestResult {
        let link = "https://hr.example.test/payslips/2026-11";
        let answer = json!({"year": 2026, "payslips": [
            {"period_id": "2026-11", "pay_date": "2026-11-27", "download_url": link}]});
        let card = draw("list_payslips", json!({"year": 2026}), answer)?;
        assert!(texts(&card).contains("**November 2026**\nPaid 27 Nov 2026"));
        assert_eq!(events(&card, "open_link"), [&json!({"url": link})]);
        Ok(())
    }

    #[test]
    fn card_page_keeps_focus_touch_target_and_motion_rules() {
        for rule in [
            "--a2ui-color-border: var(--color-border-primary, light-dark(#76828d, #8a8780));",
            "#app :focus-visible",
            "outline: 3px solid light-dark(#0b5cad, #7ab4ff);",
            "body .a2ui-button {\n  min-height: 44px;",
            "body .a2ui-chip {\n  min-height: 44px;",
            "body label.a2ui-checkbox {\n  min-height: 44px;",
            "@media (prefers-reduced-motion: reduce)",
        ] {
            assert!(PAGE.contains(rule), "card.html missing: {rule}");
        }
    }
}
