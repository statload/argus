//! The server-rendered pages of the OAuth flow: sign-in, consent, messages. No script; every
//! value is HTML-escaped (a client name is whatever the client registered).

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

const STYLE: &str = "body{font:15px/1.5 system-ui,sans-serif;max-width:30rem;margin:3rem auto;padding:0 1rem;color:#1d1d1f}\
h1{font-size:1.3rem}label{display:block;margin:.8rem 0 .2rem}input,select{width:100%;padding:.45rem;font:inherit;box-sizing:border-box}\
.row{display:flex;gap:.6rem;margin-top:1.2rem}button{padding:.5rem 1rem;font:inherit;cursor:pointer}\
.muted{color:#666;font-size:.9rem}.warn{background:#fff4e5;padding:.6rem;border-radius:4px}.err{color:#b00020}code{font-size:.9rem}";

fn html(status: StatusCode, title: &str, body: &str) -> Response {
    let doc = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{} · Argus</title><style>{STYLE}</style></head><body>{body}</body></html>",
        escape(title)
    );
    let mut res = (status, doc).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    // `same-origin`, not `no-referrer`: under `no-referrer` a browser posts the forms with
    // `Origin: null` (Fetch, "append a request Origin header"), and the forms check Origin. Still
    // no referrer leaves for another site, the client's redirect URI included.
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    // No `form-action`: the consent form's answer is a redirect to the client.
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'"),
    );
    res
}

pub fn message(title: &str, text: &str, status: StatusCode) -> Response {
    html(status, title, &format!("<h1>{}</h1><p>{}</p>", escape(title), escape(text)))
}

/// A same-site navigation to `path`, so that the SameSite=Strict session cookie is sent.
pub fn continue_to(path: &str) -> Response {
    let p = escape(path);
    let body = format!("<meta http-equiv=\"refresh\" content=\"0;url={p}\"><h1>Connect to Argus</h1><p><a href=\"{p}\">Continue</a></p>");
    html(StatusCode::OK, "Connect to Argus", &body)
}

fn client_line(client_name: &str, redirect_host: &str) -> String {
    format!(
        "<p><b><bdi>{}</bdi></b> <span class=\"muted\">(name given by the client, not verified)</span> asks for <b>read-only</b> access to one Argus project. \
After you decide you are sent to <code>{}</code>.</p>",
        escape(client_name),
        escape(redirect_host)
    )
}

pub fn sign_in(request: &str, client_name: &str, redirect_host: &str, error: Option<&str>) -> Response {
    let err = error.map(|e| format!("<p class=\"err\">{}</p>", escape(e))).unwrap_or_default();
    let body = format!(
        "<h1>Sign in to connect</h1>{}{err}<form method=\"post\" action=\"/oauth/login\">\
<input type=\"hidden\" name=\"request\" value=\"{}\">\
<label for=\"email\">E-mail</label><input id=\"email\" name=\"email\" type=\"email\" autocomplete=\"username\" required>\
<label for=\"password\">Password</label><input id=\"password\" name=\"password\" type=\"password\" autocomplete=\"current-password\" required>\
<div class=\"row\"><button type=\"submit\">Sign in</button></div></form>",
        client_line(client_name, redirect_host),
        escape(request)
    );
    html(StatusCode::OK, "Sign in", &body)
}

pub struct ConsentView<'a> {
    pub request: &'a str,
    pub csrf: &'a str,
    pub email: &'a str,
    pub client_name: &'a str,
    pub redirect_host: &'a str,
    pub loopback: bool,
    /// (project id, label)
    pub projects: &'a [(String, String)],
}

pub fn consent(v: &ConsentView<'_>) -> Response {
    if v.projects.is_empty() {
        return message("No project", "Your account belongs to no project, so there is nothing to connect.", StatusCode::OK);
    }
    let options: String = v.projects.iter().map(|(id, label)| format!("<option value=\"{}\">{}</option>", escape(id), escape(label))).collect();
    let loopback = if v.loopback {
        "<p class=\"warn\">The answer goes to a program on <b>this computer</b> (for example Claude Code). Approve only if you just started connecting from it.</p>"
    } else {
        ""
    };
    let body = format!(
        "<h1>Allow access to Argus?</h1>{}{loopback}\
<form method=\"post\" action=\"/oauth/consent\">\
<input type=\"hidden\" name=\"request\" value=\"{}\"><input type=\"hidden\" name=\"csrf\" value=\"{}\">\
<label for=\"project\">Project</label><select id=\"project\" name=\"project\">{options}</select>\
<p class=\"muted\">It will be able to read this project's issues, events, sessions, traces, releases and the documents built from them, \
as {} can, and change nothing. Every tool call is written to the audit log. You can revoke the connection at any time.</p>\
<div class=\"row\"><button type=\"submit\" name=\"decision\" value=\"approve\">Allow</button>\
<button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button></div></form>",
        client_line(v.client_name, v.redirect_host),
        escape(v.request),
        escape(v.csrf),
        escape(v.email)
    );
    html(StatusCode::OK, "Allow access", &body)
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes_markup() {
        assert_eq!(super::escape("<b x=\"1\">&'"), "&lt;b x=&quot;1&quot;&gt;&amp;&#39;");
    }
}
