//! Suwayomi GraphQL client. The live schema is read at start-up (one type per query:
//! Suwayomi rejects introspection that lists `__Type.fields` more than once) and the
//! queries only ask for fields that exist.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::error::{AppError, AppResult, ErrorCode};

/// Username and password for a Suwayomi that has a login.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Credentials({}, <redacted>)", self.username)
    }
}

/// How Suwayomi let Biboo in, kept between requests (`Engine` holds one per reader).
/// Suwayomi's login modes: NONE and BASIC_AUTH need nothing beyond the Basic header
/// sent with every request; SIMPLE_LOGIN gives a session cookie for its login form;
/// UI_LOGIN gives a JWT for the GraphQL `login` mutation.
#[derive(Debug, Default)]
pub struct Session {
    cookie: Option<String>,
    token: Option<String>,
}

pub type SharedSession = Arc<Mutex<Session>>;

#[derive(Debug, Clone)]
pub struct Suwayomi {
    base: String,
    http: reqwest::Client,
    login: reqwest::Client,
    credentials: Option<Credentials>,
    session: SharedSession,
    /// The user's own Suwayomi: errors name it as theirs.
    external: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub query: HashSet<String>,
    pub mutation: HashSet<String>,
    pub manga: HashSet<String>,
}

impl Schema {
    pub fn missing(&self) -> Vec<String> {
        let mut m = Vec::new();
        for f in ["categories", "mangas"] {
            if !self.query.contains(f) {
                m.push(format!("Query.{f}"));
            }
        }
        for f in ["createCategory", "updateMangaCategories"] {
            if !self.mutation.contains(f) {
                m.push(format!("Mutation.{f}"));
            }
        }
        for f in ["id", "title", "inLibrary", "categories"] {
            if !self.manga.contains(f) {
                m.push(format!("MangaType.{f}"));
            }
        }
        m
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryManga {
    pub id: i64,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub download_count: u32,
    pub categories: Vec<String>,
    /// Epoch seconds of the newest activity Suwayomi knows about.
    pub updated_at: i64,
}

/// A manga of Suwayomi's Local source: where Biboo publishes translated chapters,
/// one folder per series (`url` is the folder name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEntry {
    pub id: i64,
    pub title: String,
    pub url: String,
}

/// Parses `{ mangas { nodes { id title url } } }`.
pub fn parse_local_entries(data: &Value) -> Vec<LocalEntry> {
    data["mangas"]["nodes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|n| {
                    Some(LocalEntry {
                        id: n["id"].as_i64()?,
                        title: n["title"].as_str().unwrap_or_default().to_string(),
                        url: n["url"].as_str().unwrap_or_default().to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Deserialize)]
struct GqlResponse {
    data: Option<Value>,
    errors: Option<Vec<GqlError>>,
}

#[derive(Deserialize)]
struct GqlError {
    message: String,
}

/// One GraphQL answer before it is judged.
enum Answer {
    Data(Value),
    /// HTTP 401, or a GraphQL error Suwayomi raises for a missing login.
    Unauthorized(String),
}

impl Suwayomi {
    /// Biboo's own reader on this PC: no login.
    pub fn new(port: u16) -> Self {
        Self::at(
            format!("http://127.0.0.1:{port}"),
            None,
            Arc::default(),
            false,
        )
    }

    /// Any Suwayomi: `base` is `http://host:port[/subpath]` without a trailing slash.
    pub fn at(
        base: String,
        credentials: Option<Credentials>,
        session: SharedSession,
        external: bool,
    ) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            http: crate::net::client(Duration::from_secs(30)),
            login: crate::net::client_no_redirects(Duration::from_secs(30)),
            credentials,
            session,
            external,
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Basic credentials, the session cookie and the token, whichever there are.
    async fn authorise(&self, mut req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let session = self.session.lock().await;
        if let Some(cookie) = &session.cookie {
            req = req.header(reqwest::header::COOKIE, cookie);
        }
        if let Some(token) = &session.token {
            // UI_LOGIN reads a bearer token from the one Authorization header.
            req = req.bearer_auth(token);
        } else if let Some(c) = &self.credentials {
            req = req.basic_auth(&c.username, Some(&c.password));
        }
        req
    }

    async fn post_graphql(&self, query: &str, variables: &Value) -> AppResult<Answer> {
        let req = self
            .http
            .post(format!("{}/api/graphql", self.base))
            .json(&json!({ "query": query, "variables": variables }));
        let resp = self
            .authorise(req)
            .await
            .send()
            .await
            .map_err(|e| self.unreachable(&e.to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Ok(Answer::Unauthorized(format!("HTTP {status}")));
        }
        let body: GqlResponse = resp
            .json()
            .await
            .map_err(|e| AppError::internal(format!("suwayomi {status}: {e}")))?;
        if let Some(errors) = body.errors.filter(|e| !e.is_empty()) {
            let text = errors
                .iter()
                .map(|e| e.message.lines().next().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("; ");
            if errors.iter().any(|e| is_auth_message(&e.message)) {
                return Ok(Answer::Unauthorized(text));
            }
            return Err(AppError::internal(format!("suwayomi graphql: {text}")));
        }
        body.data
            .map(Answer::Data)
            .ok_or_else(|| AppError::internal("suwayomi graphql: no data"))
    }

    pub async fn graphql(&self, query: &str, variables: Value) -> AppResult<Value> {
        match self.post_graphql(query, &variables).await? {
            Answer::Data(d) => return Ok(d),
            Answer::Unauthorized(why) if self.credentials.is_none() => {
                return Err(self.login_needed(&why))
            }
            Answer::Unauthorized(_) => {}
        }
        // Logged out (no session yet, or it expired): log in once and ask again.
        self.log_in().await?;
        match self.post_graphql(query, &variables).await? {
            Answer::Data(d) => Ok(d),
            Answer::Unauthorized(why) => Err(self.login_refused(&why)),
        }
    }

    /// SIMPLE_LOGIN's form first, then UI_LOGIN's mutation. Either leaves what it got in
    /// the session; which one the server uses shows on the next request.
    async fn log_in(&self) -> AppResult<()> {
        let Some(c) = self.credentials.clone() else {
            return Err(self.login_needed("no credentials"));
        };
        {
            let mut s = self.session.lock().await;
            s.cookie = None;
            s.token = None;
        }
        match self.form_login(&c).await {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => tracing::debug!(error = ?e, "suwayomi form login"),
        }
        let d = self
            .post_graphql(
                "mutation($u:String!,$p:String!){ login(input:{username:$u,password:$p}) { accessToken } }",
                &json!({ "u": c.username, "p": c.password }),
            )
            .await;
        match d {
            Ok(Answer::Data(d)) => {
                if let Some(t) = d["login"]["accessToken"].as_str() {
                    self.session.lock().await.token = Some(t.to_string());
                    return Ok(());
                }
                Err(self.login_refused("login returned no token"))
            }
            Ok(Answer::Unauthorized(why)) => Err(self.login_refused(&why)),
            // Older servers have no `login` mutation; wrong credentials end here too.
            Err(e) => Err(self.login_refused(&e.detail.unwrap_or(e.message))),
        }
    }

    /// Suwayomi's SIMPLE_LOGIN form (`/login.html`, with a CSRF token tied to the
    /// session). `Ok(true)` when it accepted the credentials (303 with a new session).
    async fn form_login(&self, c: &Credentials) -> AppResult<bool> {
        let url = format!("{}/login.html", self.base);
        let page = self
            .login
            .get(&url)
            .send()
            .await
            .map_err(|e| self.unreachable(&e.to_string()))?;
        if !page.status().is_success() {
            return Ok(false);
        }
        let Some(cookie) = session_cookie(page.headers()) else {
            return Ok(false);
        };
        let html = page.text().await.unwrap_or_default();
        let Some(csrf) = csrf_token(&html) else {
            return Ok(false);
        };
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("user", &c.username)
            .append_pair("pass", &c.password)
            .append_pair("csrf-token", &csrf)
            .finish();
        let resp = self
            .login
            .post(&url)
            .header(reqwest::header::COOKIE, &cookie)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body)
            .send()
            .await
            .map_err(|e| self.unreachable(&e.to_string()))?;
        if resp.status() != reqwest::StatusCode::SEE_OTHER {
            return Ok(false);
        }
        // The server gives the logged-in session a new id.
        let cookie = session_cookie(resp.headers()).unwrap_or(cookie);
        self.session.lock().await.cookie = Some(cookie);
        Ok(true)
    }

    fn unreachable(&self, detail: &str) -> AppError {
        if self.external {
            AppError::new(
                ErrorCode::ReaderUnreachable,
                format!("Can't reach your Suwayomi at {}", self.base),
            )
            .with_detail(detail)
        } else {
            unreachable_err(detail)
        }
    }

    fn login_needed(&self, detail: &str) -> AppError {
        AppError::new(
            ErrorCode::ReaderLogin,
            "Your Suwayomi asks for a login, so Biboo can't see your library",
        )
        .with_detail(format!(
            "Suwayomi at {} answered {detail}. Enter its username and password in Settings > Suwayomi.",
            self.base
        ))
    }

    fn login_refused(&self, detail: &str) -> AppError {
        AppError::new(
            ErrorCode::ReaderLogin,
            "Your Suwayomi didn't accept Biboo's username and password",
        )
        .with_detail(format!(
            "Suwayomi at {}: {detail}. Check the username and password in Settings > Suwayomi.",
            self.base
        ))
    }

    /// True when the server answers a trivial query.
    pub async fn ping(&self) -> bool {
        self.graphql("{ aboutServer { version } }", json!({}))
            .await
            .is_ok()
    }

    pub async fn version(&self) -> AppResult<String> {
        let d = self
            .graphql("{ aboutServer { version } }", json!({}))
            .await?;
        Ok(d["aboutServer"]["version"]
            .as_str()
            .unwrap_or_default()
            .to_string())
    }

    async fn type_fields(&self, name: &str) -> AppResult<HashSet<String>> {
        let d = self
            .graphql(
                // Deprecated fields still work and some Biboo uses are deprecated in
                // newer servers (e.g. MangaType.inLibrary in v2.4 previews).
                "query($n:String!){ __type(name:$n){ fields(includeDeprecated:true) { name } } }",
                json!({ "n": name }),
            )
            .await?;
        Ok(d["__type"]["fields"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|f| f["name"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn introspect(&self) -> AppResult<Schema> {
        let schema = Schema {
            query: self.type_fields("Query").await?,
            mutation: self.type_fields("Mutation").await?,
            manga: self.type_fields("MangaType").await?,
        };
        let missing = schema.missing();
        if !missing.is_empty() {
            return Err(AppError::internal(format!(
                "Suwayomi schema is missing fields Biboo uses: {}",
                missing.join(", ")
            )));
        }
        Ok(schema)
    }

    /// The reader works for Biboo: every field it uses exists and the queries it runs
    /// succeed. The schema alone is not enough: v2.4.2373 (stable) answers and lists every
    /// field on a database a v2.4.2512 preview migrated, but every library query fails
    /// ("Column MANGA.IN_LIBRARY not found").
    /// Returns the schema and the number of series in the library.
    pub async fn health(&self) -> AppResult<(Schema, usize)> {
        let schema = self.introspect().await?;
        let series = self.library(&schema).await?.len();
        self.categories().await?;
        Ok((schema, series))
    }

    pub async fn categories(&self) -> AppResult<Vec<(i64, String)>> {
        let d = self
            .graphql("{ categories { nodes { id name } } }", json!({}))
            .await?;
        Ok(d["categories"]["nodes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| Some((c["id"].as_i64()?, c["name"].as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Returns the id of the category, creating it when it does not exist.
    pub async fn ensure_category(&self, name: &str) -> AppResult<i64> {
        if let Some((id, _)) = self
            .categories()
            .await?
            .into_iter()
            .find(|(_, n)| n == name)
        {
            return Ok(id);
        }
        let d = self
            .graphql(
                "mutation($name:String!){ createCategory(input:{name:$name}) { category { id name } } }",
                json!({ "name": name }),
            )
            .await?;
        d["createCategory"]["category"]["id"]
            .as_i64()
            .ok_or_else(|| AppError::internal("createCategory returned no id"))
    }

    pub async fn set_manga_category(
        &self,
        manga_id: i64,
        category_id: i64,
        add: bool,
    ) -> AppResult<()> {
        let patch = if add {
            json!({ "addToCategories": [category_id] })
        } else {
            json!({ "removeFromCategories": [category_id] })
        };
        self.graphql(
            "mutation($id:Int!,$patch:UpdateMangaCategoriesPatchInput!){ updateMangaCategories(input:{id:$id, patch:$patch}) { clientMutationId } }",
            json!({ "id": manga_id, "patch": patch }),
        )
        .await?;
        Ok(())
    }

    /// Every manga in the library, except the local source (id 0) where translated
    /// chapters appear: those are the same series, not new ones.
    pub async fn library(&self, schema: &Schema) -> AppResult<Vec<LibraryManga>> {
        let optional: Vec<&str> = [
            "thumbnailUrl",
            "downloadCount",
            "inLibraryAt",
            "lastFetchedAt",
            "chaptersLastFetchedAt",
            "sourceId",
        ]
        .into_iter()
        .filter(|f| schema.manga.contains(*f))
        .collect();
        let query = format!(
            "query($first:Int!,$offset:Int!){{ mangas(condition:{{inLibrary:true}}, first:$first, offset:$offset) {{ totalCount nodes {{ id title {} categories {{ nodes {{ name }} }} }} }} }}",
            optional.join(" ")
        );
        let mut out = Vec::new();
        let page = 500;
        let mut offset = 0;
        loop {
            let d = self
                .graphql(&query, json!({ "first": page, "offset": offset }))
                .await?;
            let nodes = d["mangas"]["nodes"].as_array().cloned().unwrap_or_default();
            let total = d["mangas"]["totalCount"].as_u64().unwrap_or(0) as usize;
            out.extend(nodes.iter().filter_map(parse_manga));
            offset += nodes.len();
            if nodes.is_empty() || offset >= total {
                break;
            }
        }
        Ok(out)
    }

    /// Chapter name -> chapter number for one manga.
    pub async fn chapter_numbers(
        &self,
        manga_id: i64,
    ) -> AppResult<std::collections::HashMap<String, f64>> {
        let d = self
            .graphql(
                "query($id:Int!){ manga(id:$id) { chapters { nodes { name chapterNumber } } } }",
                json!({ "id": manga_id }),
            )
            .await?;
        Ok(d["manga"]["chapters"]["nodes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| {
                        Some((
                            c["name"].as_str()?.to_string(),
                            c["chapterNumber"].as_f64()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Manga of the Local source that already have an id.
    pub async fn local_entries(&self) -> AppResult<Vec<LocalEntry>> {
        let d = self
            .graphql(
                "{ mangas(condition:{sourceId:\"0\"}) { nodes { id title url } } }",
                json!({}),
            )
            .await?;
        Ok(parse_local_entries(&d))
    }

    /// Lists the Local source, which gives folders that appeared since the last listing a
    /// manga id. Read-only for the library: nothing is added to it or its categories.
    pub async fn list_local_source(&self) -> AppResult<()> {
        for page in 1..=50 {
            let d = self
                .graphql(
                    "mutation($page:Int!){ fetchSourceManga(input:{source:\"0\", type:POPULAR, page:$page}) { hasNextPage } }",
                    json!({ "page": page }),
                )
                .await?;
            if d["fetchSourceManga"]["hasNextPage"].as_bool() != Some(true) {
                break;
            }
        }
        Ok(())
    }

    /// Cover image bytes and content type.
    pub async fn thumbnail(&self, path: &str) -> AppResult<(Vec<u8>, String)> {
        let url = if path.starts_with("http") {
            path.to_string()
        } else {
            format!("{}{}", self.base, path)
        };
        let resp = self
            .authorise(self.http.get(url))
            .await
            .send()
            .await
            .map_err(|e| self.unreachable(&e.to_string()))?;
        if !resp.status().is_success() {
            return Err(AppError::not_found(format!("thumbnail {}", resp.status())));
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_string();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| AppError::internal(e.to_string()))?;
        Ok((bytes.to_vec(), ct))
    }
}

/// Suwayomi's message for a request without a (valid) login: "Unauthorized" or
/// "Forbidden", followed by a stack trace in GraphQL errors.
fn is_auth_message(message: &str) -> bool {
    let first = message.lines().next().unwrap_or_default().trim();
    first.starts_with("Unauthorized") || first.starts_with("Forbidden")
}

/// `JSESSIONID=...` from a Set-Cookie header, ready to send back.
fn session_cookie(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .find(|kv| kv.trim_start().starts_with("JSESSIONID="))
        .map(|kv| kv.trim().to_string())
}

/// The hidden `csrf-token` value of Suwayomi's login form.
fn csrf_token(html: &str) -> Option<String> {
    let at = html.find("name=\"csrf-token\"")?;
    let rest = &html[at..];
    let v = rest.find("value=\"")? + "value=\"".len();
    let end = rest[v..].find('"')?;
    Some(rest[v..v + end].to_string()).filter(|t| !t.is_empty())
}

fn unreachable_err(detail: &str) -> AppError {
    AppError::new(
        crate::error::ErrorCode::Internal,
        "The reader isn't responding right now.",
    )
    .with_detail(detail)
}

fn long_string(v: &Value) -> i64 {
    match v {
        Value::String(s) => s.parse().unwrap_or(0),
        Value::Number(n) => n.as_i64().unwrap_or(0),
        _ => 0,
    }
}

pub fn parse_manga(v: &Value) -> Option<LibraryManga> {
    if v.get("sourceId").map(long_string) == Some(0)
        && v.get("sourceId").is_some_and(|s| !s.is_null())
    {
        return None;
    }
    let mut updated = 0i64;
    for k in ["inLibraryAt", "lastFetchedAt", "chaptersLastFetchedAt"] {
        updated = updated.max(normalise_epoch(long_string(&v[k])));
    }
    Some(LibraryManga {
        id: v["id"].as_i64()?,
        title: v["title"].as_str()?.to_string(),
        thumbnail_url: v["thumbnailUrl"].as_str().map(String::from),
        download_count: v["downloadCount"].as_u64().unwrap_or(0) as u32,
        categories: v["categories"]["nodes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| c["name"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        updated_at: updated,
    })
}

/// Suwayomi mixes epoch seconds and milliseconds across fields.
fn normalise_epoch(v: i64) -> i64 {
    if v > 100_000_000_000 {
        v / 1000
    } else {
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_library_node_and_skips_local_source() {
        let node = json!({
            "id": 12, "title": "Spy x Family", "thumbnailUrl": "/api/v1/manga/12/thumbnail",
            "downloadCount": 7, "inLibraryAt": "1765000000", "lastFetchedAt": "1765100000000",
            "sourceId": "2499283573021220255",
            "categories": {"nodes": [{"name": "Auto Translate"}]}
        });
        let m = parse_manga(&node).unwrap();
        assert_eq!(m.id, 12);
        assert_eq!(m.download_count, 7);
        assert_eq!(m.categories, vec!["Auto Translate"]);
        assert_eq!(m.updated_at, 1_765_100_000);
        let local =
            json!({"id": 3, "title": "Spy x Family", "sourceId": "0", "categories": {"nodes": []}});
        assert!(parse_manga(&local).is_none());
    }

    /// Answers GraphQL POSTs on a local port with `reply(body)` until the test ends.
    fn fake_graphql(reply: fn(&str) -> Value) -> u16 {
        use std::io::{BufRead, BufReader, Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in l.incoming().flatten() {
                let mut r = BufReader::new(stream);
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = r.read_exact(&mut body);
                let out = reply(&String::from_utf8_lossy(&body)).to_string();
                let _ = write!(
                    r.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    out.len(),
                    out
                );
            }
        });
        port
    }

    #[tokio::test]
    async fn introspection_sees_deprecated_fields() {
        // Suwayomi v2.4.2512 preview marks MangaType.inLibrary/downloadCount deprecated
        // (moved under `user`); they still work but are hidden unless asked for.
        let port = fake_graphql(|body| {
            let deprecated = body.contains("includeDeprecated:true");
            let names: Vec<&str> = if body.contains("\"Query\"") {
                vec!["categories", "mangas"]
            } else if body.contains("\"Mutation\"") {
                vec!["createCategory", "updateMangaCategories"]
            } else if deprecated {
                vec!["id", "title", "inLibrary", "categories", "downloadCount"]
            } else {
                vec!["id", "title", "categories"]
            };
            let fields: Vec<Value> = names.iter().map(|n| json!({ "name": n })).collect();
            json!({ "data": { "__type": { "fields": fields } } })
        });
        let s = Suwayomi::new(port).introspect().await.unwrap();
        assert!(s.manga.contains("downloadCount"));
    }

    #[tokio::test]
    async fn health_fails_when_library_queries_fail() {
        // v2.4.2373 on a database a v2.4.2512 preview migrated (seen 2026-12-14).
        let port = fake_graphql(|body| {
            if body.contains("__type") {
                let names: Vec<&str> = if body.contains("\"Query\"") {
                    vec!["categories", "mangas"]
                } else if body.contains("\"Mutation\"") {
                    vec!["createCategory", "updateMangaCategories"]
                } else {
                    vec!["id", "title", "inLibrary", "categories"]
                };
                let fields: Vec<Value> = names.iter().map(|n| json!({ "name": n })).collect();
                return json!({ "data": { "__type": { "fields": fields } } });
            }
            json!({ "errors": [{ "message": "Column \"MANGA.IN_LIBRARY\" not found" }], "data": null })
        });
        let e = Suwayomi::new(port).health().await.unwrap_err();
        assert!(e.detail.unwrap_or_default().contains("IN_LIBRARY"));
    }

    #[test]
    fn schema_check_names_missing_fields() {
        let s = Schema::default();
        let m = s.missing();
        assert!(m.contains(&"Mutation.createCategory".to_string()));
        assert!(m.contains(&"MangaType.title".to_string()));
    }

    struct Req {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Req {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    type Reply = (u16, Vec<(&'static str, String)>, String);

    /// A tiny HTTP server answering each request with `reply`.
    fn fake_server(reply: fn(&Req) -> Reply) -> u16 {
        use std::io::{BufRead, BufReader, Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in l.incoming().flatten() {
                let mut r = BufReader::new(stream);
                let mut first = String::new();
                let _ = r.read_line(&mut first);
                let mut parts = first.split_whitespace();
                let (method, path) = (
                    parts.next().unwrap_or_default().to_string(),
                    parts.next().unwrap_or_default().to_string(),
                );
                let mut headers = Vec::new();
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.trim_end().split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                        headers.push((k.trim().to_string(), v.trim().to_string()));
                    }
                }
                let mut body = vec![0u8; len];
                let _ = r.read_exact(&mut body);
                let req = Req {
                    method,
                    path,
                    headers,
                    body: String::from_utf8_lossy(&body).into_owned(),
                };
                let (status, extra, out) = reply(&req);
                let mut head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    out.len()
                );
                for (k, v) in extra {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                let _ = write!(r.get_mut(), "{head}\r\n{out}");
            }
        });
        port
    }

    fn ok_data() -> Reply {
        (
            200,
            vec![("Content-Type", "application/json".into())],
            json!({"data":{"aboutServer":{"version":"v2.1.1867"}}}).to_string(),
        )
    }

    fn unauthorized_gql() -> Reply {
        (
            200,
            vec![("Content-Type", "application/json".into())],
            json!({"errors":[{"message":"Unauthorized\r\n\r\njava.lang.IllegalStateException: Unauthorized\n\tat ..."}],"data":null}).to_string(),
        )
    }

    fn client(port: u16, user: Option<(&str, &str)>) -> Suwayomi {
        Suwayomi::at(
            format!("http://127.0.0.1:{port}/"),
            user.map(|(u, p)| Credentials {
                username: u.into(),
                password: p.into(),
            }),
            Arc::default(),
            true,
        )
    }

    #[tokio::test]
    async fn basic_auth_is_sent_with_every_request() {
        let port = fake_server(|r| {
            // "biboo:secret"
            if r.header("authorization") == Some("Basic Ymlib286c2VjcmV0") {
                ok_data()
            } else {
                (
                    401,
                    vec![("WWW-Authenticate", "Basic".into())],
                    "Unauthorized".into(),
                )
            }
        });
        assert_eq!(
            client(port, Some(("biboo", "secret")))
                .version()
                .await
                .unwrap(),
            "v2.1.1867"
        );
        let e = client(port, None).version().await.unwrap_err();
        assert_eq!(e.code, ErrorCode::ReaderLogin);
        assert_eq!(
            e.message,
            "Your Suwayomi asks for a login, so Biboo can't see your library"
        );
        let e = client(port, Some(("biboo", "wrong")))
            .version()
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ReaderLogin);
        assert!(e.message.contains("didn't accept"), "{}", e.message);
    }

    #[tokio::test]
    async fn simple_login_uses_the_form_and_keeps_the_session() {
        let port = fake_server(|r| {
            match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/login.html") => (
                200,
                vec![("Set-Cookie", "JSESSIONID=before; Path=/; HttpOnly".into())],
                r#"<form method="POST"><input type="hidden" name="csrf-token" value="tok123"/></form>"#.into(),
            ),
            ("POST", "/login.html") => {
                let good = r.header("cookie") == Some("JSESSIONID=before")
                    && r.body == "user=biboo&pass=s+e%26cret&csrf-token=tok123";
                if good {
                    (303, vec![("Location", "/".into()), ("Set-Cookie", "JSESSIONID=after; Path=/".into())], String::new())
                } else {
                    (200, vec![], "login failed".into())
                }
            }
            ("POST", "/api/graphql") if r.header("cookie") == Some("JSESSIONID=after") => ok_data(),
            _ => unauthorized_gql(),
        }
        });
        let c = client(port, Some(("biboo", "s e&cret")));
        assert_eq!(c.version().await.unwrap(), "v2.1.1867");
        assert_eq!(
            c.session.lock().await.cookie.as_deref(),
            Some("JSESSIONID=after")
        );
        // The session is reused, not logged into again.
        assert_eq!(c.version().await.unwrap(), "v2.1.1867");
    }

    #[tokio::test]
    async fn ui_login_gets_a_token_from_the_login_mutation() {
        let port = fake_server(|r| match (r.method.as_str(), r.path.as_str()) {
            // UI_LOGIN still serves the form, but the form's session doesn't count.
            ("GET", "/login.html") => (
                200,
                vec![("Set-Cookie", "JSESSIONID=x; Path=/".into())],
                r#"<input type="hidden" name="csrf-token" value="t"/>"#.into(),
            ),
            ("POST", "/login.html") => (200, vec![], "form".into()),
            ("POST", "/api/graphql") if r.body.contains("login(input") => {
                if r.body.contains("\"p\":\"pw\"") {
                    (
                        200,
                        vec![("Content-Type", "application/json".into())],
                        json!({"data":{"login":{"accessToken":"jwt-1"}}}).to_string(),
                    )
                } else {
                    (200, vec![("Content-Type", "application/json".into())],
                     json!({"errors":[{"message":"Incorrect username or password."}],"data":null}).to_string())
                }
            }
            ("POST", "/api/graphql") if r.header("authorization") == Some("Bearer jwt-1") => {
                ok_data()
            }
            _ => unauthorized_gql(),
        });
        let c = client(port, Some(("admin", "pw")));
        assert_eq!(c.version().await.unwrap(), "v2.1.1867");
        assert_eq!(c.session.lock().await.token.as_deref(), Some("jwt-1"));
        let e = client(port, Some(("admin", "nope")))
            .version()
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ReaderLogin);
        assert!(e.detail.unwrap().contains("Incorrect username or password"));
    }

    #[tokio::test]
    async fn an_unreachable_external_reader_is_named_by_its_address() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let e = client(port, None).version().await.unwrap_err();
        assert_eq!(e.code, ErrorCode::ReaderUnreachable);
        assert_eq!(
            e.message,
            format!("Can't reach your Suwayomi at http://127.0.0.1:{port}")
        );
    }

    #[test]
    fn login_form_parts_are_read() {
        assert_eq!(
            csrf_token(r#"<input type="hidden" name="csrf-token" value="ab-12"/>"#).as_deref(),
            Some("ab-12")
        );
        assert_eq!(csrf_token("<form></form>"), None);
        let mut h = reqwest::header::HeaderMap::new();
        h.append(reqwest::header::SET_COOKIE, "other=1".parse().unwrap());
        h.append(
            reqwest::header::SET_COOKIE,
            "JSESSIONID=abc; Path=/; HttpOnly".parse().unwrap(),
        );
        assert_eq!(session_cookie(&h).as_deref(), Some("JSESSIONID=abc"));
        assert!(is_auth_message("Unauthorized\r\n\r\nstack"));
        assert!(!is_auth_message("Column MANGA.IN_LIBRARY not found"));
    }
}
