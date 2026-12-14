//! Suwayomi GraphQL client. The live schema is read at start-up (one type per query:
//! Suwayomi rejects introspection that lists `__Type.fields` more than once) and the
//! queries only ask for fields that exist.

use std::collections::HashSet;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone)]
pub struct Suwayomi {
    base: String,
    http: reqwest::Client,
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

impl Suwayomi {
    pub fn new(port: u16) -> Self {
        Self {
            base: format!("http://127.0.0.1:{port}"),
            http: crate::net::client(Duration::from_secs(30)),
        }
    }

    pub async fn graphql(&self, query: &str, variables: Value) -> AppResult<Value> {
        let resp = self
            .http
            .post(format!("{}/api/graphql", self.base))
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await
            .map_err(|e| unreachable_err(&e.to_string()))?;
        let status = resp.status();
        let body: GqlResponse = resp
            .json()
            .await
            .map_err(|e| AppError::internal(format!("suwayomi {status}: {e}")))?;
        if let Some(errors) = body.errors.filter(|e| !e.is_empty()) {
            return Err(AppError::internal(format!(
                "suwayomi graphql: {}",
                errors
                    .iter()
                    .map(|e| e.message.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            )));
        }
        body.data
            .ok_or_else(|| AppError::internal("suwayomi graphql: no data"))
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
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| unreachable_err(&e.to_string()))?;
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
}
