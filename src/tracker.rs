use std::env;
use std::fmt;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::util::{run, which};

#[derive(Clone, Debug, Serialize)]
pub struct Issue {
    pub key: String,
    pub project_key: String,
    pub title: String,
    pub status: String,
    pub category: String,
    pub kind: String,
    pub assignee: String,
    pub priority: String,
    pub url: String,
}

pub struct Detail {
    pub issue: Issue,
    pub description: String,
}

#[derive(Clone, Copy)]
pub enum Stage {
    Doing,
    Review,
}

pub struct Account {
    pub kind: String,
    pub site: String,
    pub account: String,
    pub secret: String,
}

pub trait Tracker {
    fn whoami(&self) -> Result<String>;
    fn search(&self, project_key: &str, filter: &str) -> Result<Vec<Issue>>;
    fn get(&self, key: &str) -> Result<Detail>;
    fn create(&self, project_key: &str, kind: &str, title: &str, body: &str) -> Result<Issue>;
    // Returns the new status name, or None when the workflow has no such step.
    fn advance(&self, key: &str, to: Stage) -> Result<Option<String>>;
    fn comment(&self, key: &str, text: &str) -> Result<()>;
}

#[derive(Debug)]
pub struct Rejected(String);

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Rejected {}

pub fn needs_token(kind: &str) -> bool {
    kind != "file"
}

pub fn open(a: &Account) -> Result<Box<dyn Tracker>> {
    match a.kind.as_str() {
        "file" => Ok(Box::new(IssueFile {
            path: a.site.clone(),
            account: a.account.clone(),
        })),
        _ => connect(a, secret(&a.secret, &a.account)?),
    }
}

pub fn connect(a: &Account, token: String) -> Result<Box<dyn Tracker>> {
    match a.kind.as_str() {
        "jira" => Ok(Box::new(Jira::new(a, token))),
        other => bail!("unknown tracker kind: {other}"),
    }
}

pub fn store_secret(service: &str, account: &str, token: &str) -> Result<()> {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let (mut cmd, input) = if which("security").is_some() {
        let hex: String = token.bytes().map(|b| format!("{b:02x}")).collect();
        let mut c = Command::new("security");
        c.arg("-i");
        let line = format!(
            "add-generic-password -U -s {} -a {} -X {hex}\n",
            quote(service),
            quote(account)
        );
        (c, line)
    } else if which("secret-tool").is_some() {
        let mut c = Command::new("secret-tool");
        c.args(["store", "--label", service, "service", service, "account", account]);
        (c, token.to_string())
    } else {
        bail!("no keychain found to store the token in");
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("could not start the keychain tool")?;
    let written = child.stdin.take().map(|mut s| s.write_all(input.as_bytes()));
    let status = child.wait()?;
    if !status.success() || !matches!(written, Some(Ok(()))) {
        bail!("could not store the token in keychain service {service}");
    }
    Ok(())
}

pub fn secret(service: &str, account: &str) -> Result<String> {
    if let Ok(token) = env::var("TRANTOR_TRACKER_TOKEN") {
        return Ok(token);
    }
    let mut cmd = if which("security").is_some() {
        let mut c = Command::new("security");
        c.args(["find-generic-password", "-s", service, "-a", account, "-w"]);
        c
    } else if which("secret-tool").is_some() {
        let mut c = Command::new("secret-tool");
        c.args(["lookup", "service", service, "account", account]);
        c
    } else {
        bail!("no keychain found; set TRANTOR_TRACKER_TOKEN");
    };
    let token = run(&mut cmd)
        .with_context(|| format!("no keychain entry for service {service}, account {account}"))?;
    Ok(token.trim().to_string())
}

fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = u32::from_be_bytes([0, b[0], b[1], b[2]]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

struct Jira {
    site: String,
    auth: String,
    agent: ureq::Agent,
}

impl Jira {
    fn new(a: &Account, token: String) -> Jira {
        Jira {
            site: a.site.trim_end_matches('/').to_string(),
            auth: format!("Basic {}", base64(format!("{}:{token}", a.account).as_bytes())),
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(20)))
                .http_status_as_error(false)
                .build()
                .into(),
        }
    }

    fn call(&self, method: &str, path: &str, query: &[(&str, &str)], body: Option<Value>) -> Result<Value> {
        let url = format!("{}/rest/api/2/{path}", self.site);
        let mut response = match body {
            Some(body) => self
                .agent
                .post(&url)
                .header("Authorization", &self.auth)
                .header("Accept", "application/json")
                .send_json(&body),
            None => {
                let mut request = self
                    .agent
                    .get(&url)
                    .header("Authorization", &self.auth)
                    .header("Accept", "application/json");
                for (k, v) in query {
                    request = request.query(k, v);
                }
                request.call()
            }
        }
        .with_context(|| format!("could not reach {}", self.site))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        if !(200..300).contains(&status) {
            let hint = match status {
                401 => "; check the account and the token in the keychain",
                403 => "; the account may not have access",
                _ => "",
            };
            let detail: String = text.chars().take(200).collect();
            let message = format!("Jira answered {status} to {method} {path}{hint} {detail}");
            if status == 401 {
                return Err(Rejected(message).into());
            }
            bail!(message);
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn issue(&self, v: &Value) -> Issue {
        let f = &v["fields"];
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let key = text(&v["key"]);
        Issue {
            project_key: key.split('-').next().unwrap_or_default().to_string(),
            title: text(&f["summary"]),
            status: text(&f["status"]["name"]),
            category: match f["status"]["statusCategory"]["key"].as_str() {
                Some("done") => "done",
                Some("indeterminate") => "doing",
                _ => "todo",
            }
            .to_string(),
            kind: text(&f["issuetype"]["name"]),
            assignee: text(&f["assignee"]["displayName"]),
            priority: text(&f["priority"]["name"]),
            url: format!("{}/browse/{key}", self.site),
            key,
        }
    }
}

const FIELDS: &str = "summary,status,issuetype,assignee,priority";

impl Tracker for Jira {
    fn whoami(&self) -> Result<String> {
        let me = self.call("GET", "myself", &[], None)?;
        Ok(me["displayName"].as_str().unwrap_or("unknown").to_string())
    }

    fn search(&self, project_key: &str, filter: &str) -> Result<Vec<Issue>> {
        let scope = if filter.is_empty() {
            String::new()
        } else {
            format!(" AND ({filter})")
        };
        let base = format!(
            "project = \"{project_key}\" AND (statusCategory != Done OR updated >= -2d){scope}"
        );
        // Rank is the board order, but a project without a board has no Rank field.
        let mut found = Err(anyhow::anyhow!("no search ran"));
        for order in ["Rank ASC", "updated DESC"] {
            let jql = format!("{base} ORDER BY {order}");
            found = self.call(
                "GET",
                "search/jql",
                &[("jql", &jql), ("fields", FIELDS), ("maxResults", "200")],
                None,
            );
            if found.is_ok() {
                break;
            }
        }
        let found = found?;
        Ok(found["issues"]
            .as_array()
            .map(|issues| issues.iter().map(|v| self.issue(v)).collect())
            .unwrap_or_default())
    }

    fn get(&self, key: &str) -> Result<Detail> {
        let fields = format!("{FIELDS},description");
        let v = self.call("GET", &format!("issue/{key}"), &[("fields", &fields)], None)?;
        Ok(Detail {
            issue: self.issue(&v),
            description: v["fields"]["description"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        })
    }

    fn create(&self, project_key: &str, kind: &str, title: &str, body: &str) -> Result<Issue> {
        let mut fields = json!({
            "project": { "key": project_key },
            "issuetype": { "name": kind },
            "summary": title,
        });
        if !body.trim().is_empty() {
            fields["description"] = body.into();
        }
        let made = self.call("POST", "issue", &[], Some(json!({ "fields": fields })))?;
        let key = made["key"]
            .as_str()
            .context("Jira created the issue but returned no key")?;
        Ok(self.get(key)?.issue)
    }

    fn advance(&self, key: &str, to: Stage) -> Result<Option<String>> {
        let path = format!("issue/{key}/transitions");
        let listed = self.call("GET", &path, &[], None)?;
        let steps = listed["transitions"].as_array().cloned().unwrap_or_default();
        let name = |t: &Value| t["to"]["name"].as_str().unwrap_or_default().to_lowercase();
        let doing = |t: &Value| t["to"]["statusCategory"]["key"] == "indeterminate";
        let step = match to {
            Stage::Doing => steps
                .iter()
                .find(|t| name(t) == "in progress")
                .or_else(|| steps.iter().find(|t| doing(t) && !name(t).contains("review"))),
            Stage::Review => steps.iter().find(|t| name(t).contains("review")),
        };
        let Some(step) = step else {
            return Ok(None);
        };
        self.call("POST", &path, &[], Some(json!({ "transition": { "id": step["id"] } })))?;
        Ok(Some(step["to"]["name"].as_str().unwrap_or_default().to_string()))
    }

    fn comment(&self, key: &str, text: &str) -> Result<()> {
        self.call("POST", &format!("issue/{key}/comment"), &[], Some(json!({ "body": text })))?;
        Ok(())
    }
}

struct IssueFile {
    path: String,
    account: String,
}

impl IssueFile {
    fn load(&self) -> Result<Vec<Value>> {
        let text = fs::read_to_string(&self.path)
            .with_context(|| format!("could not read {}", self.path))?;
        serde_json::from_str(&text).with_context(|| format!("{} is not a JSON list", self.path))
    }

    fn issue(&self, v: &Value) -> Issue {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let key = text("key");
        Issue {
            project_key: key.split('-').next().unwrap_or_default().to_string(),
            title: text("title"),
            status: text("status"),
            category: text("category"),
            kind: text("kind"),
            assignee: text("assignee"),
            priority: text("priority"),
            url: format!("file://{}#{key}", self.path),
            key,
        }
    }

    fn find<'a>(issues: &'a mut [Value], key: &str) -> Result<&'a mut Value> {
        issues
            .iter_mut()
            .find(|v| v["key"] == key)
            .with_context(|| format!("no issue {key}"))
    }

    fn save(&self, issues: &[Value]) -> Result<()> {
        fs::write(&self.path, serde_json::to_string_pretty(issues)? + "\n")
            .with_context(|| format!("could not write {}", self.path))
    }
}

impl Tracker for IssueFile {
    fn whoami(&self) -> Result<String> {
        self.load()?;
        Ok(self.account.clone())
    }

    fn search(&self, project_key: &str, _filter: &str) -> Result<Vec<Issue>> {
        Ok(self
            .load()?
            .iter()
            .map(|v| self.issue(v))
            .filter(|i| i.project_key == project_key)
            .collect())
    }

    fn get(&self, key: &str) -> Result<Detail> {
        let mut issues = self.load()?;
        let v = IssueFile::find(&mut issues, key)?;
        Ok(Detail {
            issue: self.issue(v),
            description: v["description"].as_str().unwrap_or_default().to_string(),
        })
    }

    fn create(&self, project_key: &str, kind: &str, title: &str, body: &str) -> Result<Issue> {
        let mut issues = self.load()?;
        let prefix = format!("{project_key}-");
        let last = issues
            .iter()
            .filter_map(|v| v["key"].as_str()?.strip_prefix(&prefix)?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        let v = json!({
            "key": format!("{prefix}{}", last + 1),
            "title": title,
            "status": "To Do",
            "category": "todo",
            "kind": kind,
            "description": body,
        });
        let issue = self.issue(&v);
        issues.push(v);
        self.save(&issues)?;
        Ok(issue)
    }

    fn advance(&self, key: &str, to: Stage) -> Result<Option<String>> {
        let mut issues = self.load()?;
        let v = IssueFile::find(&mut issues, key)?;
        let status = match to {
            Stage::Doing => "In Progress",
            Stage::Review => match v["review"].as_str() {
                Some(status) => status,
                None => return Ok(None),
            },
        }
        .to_string();
        v["status"] = status.clone().into();
        v["category"] = "doing".into();
        self.save(&issues)?;
        Ok(Some(status))
    }

    fn comment(&self, key: &str, text: &str) -> Result<()> {
        let mut issues = self.load()?;
        let v = IssueFile::find(&mut issues, key)?;
        match v["comments"].as_array_mut() {
            Some(comments) => comments.push(text.into()),
            None => v["comments"] = json!([text]),
        }
        self.save(&issues)
    }
}
