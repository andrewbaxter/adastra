#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_the_published_aws_example() {
        let config = S3Config {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
            endpoint: None,
            region: "us-east-1".into(),
        };
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let headers =
            vec![
                ("host".to_string(), "examplebucket.s3.amazonaws.com".to_string()),
                ("range".to_string(), "bytes=0-9".to_string()),
                ("x-amz-content-sha256".to_string(), empty.to_string()),
                ("x-amz-date".to_string(), "20130524T000000Z".to_string()),
            ];
        let auth = signature(Dialect::Aws, &config, "GET", "/test.txt", &headers, empty, "20130524T000000Z");
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn timestamps_are_utc_basic_format() {
        let at = |secs: u64| timestamp(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs));
        assert_eq!(at(0), "19700101T000000Z");
        assert_eq!(at(1369353600), "20130524T000000Z");
        assert_eq!(at(951782400 + 3661), "20000229T010101Z");
    }
}

use {
    crate::{
        error::ApplyError,
        state::State,
        store::{
            Revision,
            StateStore,
            StoreError,
            encode,
        },
    },
    hmac::{
        Hmac,
        KeyInit,
        Mac,
    },
    reqwest::{
        Method,
        StatusCode,
        Url,
    },
    sha2::{
        Digest,
        Sha256,
    },
    std::fmt::Write,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    Aws,
    Gcs,
}

impl Dialect {
    fn algorithm(self) -> &'static str {
        return match self {
            Dialect::Aws => "AWS4-HMAC-SHA256",
            Dialect::Gcs => "GOOG4-HMAC-SHA256",
        };
    }

    fn header(self, name: &str) -> String {
        return match self {
            Dialect::Aws => format!("x-amz-{name}"),
            Dialect::Gcs => format!("x-goog-{name}"),
        };
    }

    fn request(self) -> &'static str {
        return match self {
            Dialect::Aws => "aws4_request",
            Dialect::Gcs => "goog4_request",
        };
    }

    fn service(self) -> &'static str {
        return match self {
            Dialect::Aws => "s3",
            Dialect::Gcs => "storage",
        };
    }
}

fn encode_path(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    return out;
}

async fn failure(name: &str, response: reqwest::Response) -> StoreError {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    return StoreError::Storage(format!("{name}: {status}: {body}"));
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    return out;
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac takes any key length");
    mac.update(data.as_bytes());
    return mac.finalize().into_bytes().to_vec();
}

fn rejected(status: StatusCode) -> bool {
    return status == StatusCode::PRECONDITION_FAILED || status == StatusCode::CONFLICT;
}

#[derive(Clone, Debug)]
pub struct S3Config {
    pub access_key_id: String,
    pub endpoint: Option<String>,
    pub region: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl S3Config {
    pub fn from_env() -> Result<S3Config, StoreError> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let need = |name: &str| var(name).ok_or_else(|| StoreError::Storage(format!("{name} is not set")));
        let endpoint = var("AWS_ENDPOINT_URL_S3").or_else(|| var("AWS_ENDPOINT_URL"));
        let region = var("AWS_REGION").or_else(|| var("AWS_DEFAULT_REGION")).ok_or_else(|| {
            return StoreError::Storage(
                "AWS_REGION is not set (for Google Cloud Storage any value works, such as `auto`)".into(),
            );
        })?;
        return Ok(S3Config {
            access_key_id: need("AWS_ACCESS_KEY_ID")?,
            secret_access_key: need("AWS_SECRET_ACCESS_KEY")?,
            session_token: var("AWS_SESSION_TOKEN"),
            endpoint: endpoint,
            region: region,
        });
    }
}

pub struct S3Store {
    base: Url,
    client: reqwest::Client,
    config: S3Config,
    dialect: Dialect,
    key: String,
}

impl S3Store {
    pub async fn delete(&self) -> Result<(), StoreError> {
        let name = self.state_key();
        let response = self.send(Method::DELETE, &name, Vec::new(), Vec::new()).await?;
        if !response.status().is_success() && response.status() != StatusCode::NOT_FOUND {
            return Err(failure(&name, response).await);
        }
        return Ok(());
    }

    pub fn from_env(bucket: &str, key: impl IntoIterator<Item = impl AsRef<str>>) -> Result<S3Store, StoreError> {
        return S3Store::new(S3Config::from_env()?, bucket, key);
    }

    pub fn new(
        config: S3Config,
        bucket: &str,
        key: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<S3Store, StoreError> {
        let mut parts = Vec::new();
        for part in key {
            let part = part.as_ref();
            if part.is_empty() || part == "." || part == ".." || part.contains('/') {
                return Err(
                    StoreError::Storage(
                        format!("state key part {part:?} must be non-empty, not `.` or `..`, and contain no `/`"),
                    ),
                );
            }
            parts.push(part.to_string());
        }
        if parts.is_empty() {
            return Err(StoreError::Storage("the state key needs at least one part".into()));
        }
        if bucket.is_empty() || bucket.contains('/') {
            return Err(StoreError::Storage(format!("bucket name {bucket:?} is not valid")));
        }
        let base = match &config.endpoint {
            Some(e) => format!("{}/{}/", e.trim_end_matches('/'), encode_path(bucket)),
            None => format!("https://{bucket}.s3.{}.amazonaws.com/", config.region),
        };
        let base = Url::parse(&base).map_err(|e| StoreError::Storage(format!("{base}: {e}")))?;
        let dialect = if base.host_str() == Some("storage.googleapis.com") {
            Dialect::Gcs
        } else {
            Dialect::Aws
        };
        return Ok(S3Store {
            base: base,
            client: reqwest::Client::new(),
            config: config,
            dialect: dialect,
            key: parts.join("/"),
        });
    }

    fn precondition(&self, revision: &Revision) -> (String, String) {
        return match (self.dialect, &revision.0) {
            (Dialect::Aws, Some(etag)) => ("if-match".into(), etag.clone()),
            (Dialect::Aws, None) => ("if-none-match".into(), "*".into()),
            (Dialect::Gcs, Some(generation)) => (self.dialect.header("if-generation-match"), generation.clone()),
            (Dialect::Gcs, None) => (self.dialect.header("if-generation-match"), "0".into()),
        };
    }

    fn revision(&self, response: &reqwest::Response) -> Option<String> {
        let name = match self.dialect {
            Dialect::Aws => "etag".to_string(),
            Dialect::Gcs => self.dialect.header("generation"),
        };
        return response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    }

    async fn send(
        &self,
        method: Method,
        name: &str,
        extra: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<reqwest::Response, StoreError> {
        let url = self.base.join(&encode_path(name)).map_err(|e| StoreError::Storage(format!("{name}: {e}")))?;
        let host = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_string(),
        };
        let stamp = timestamp(std::time::SystemTime::now());
        let payload_hash = hex(&Sha256::digest(&body));
        let mut headers =
            vec![
                ("host".to_string(), host),
                (self.dialect.header("content-sha256"), payload_hash.clone()),
                (self.dialect.header("date"), stamp.clone()),
            ];
        if let Some(token) = &self.config.session_token {
            headers.push((self.dialect.header("security-token"), token.clone()));
        }
        headers.extend(extra);
        let auth =
            signature(self.dialect, &self.config, method.as_str(), url.path(), &headers, &payload_hash, &stamp);
        let mut request = self.client.request(method, url.clone()).header("authorization", auth).body(body);
        for (k, v) in headers {
            if k != "host" {
                request = request.header(k, v);
            }
        }
        return request.send().await.map_err(|e| StoreError::Storage(format!("{url}: {e}")));
    }

    fn state_key(&self) -> String {
        return format!("{}.json", self.key);
    }
}

impl StateStore for S3Store {
    async fn load(&self) -> Result<(State, Revision), StoreError> {
        let name = self.state_key();
        let response = self.send(Method::GET, &name, Vec::new(), Vec::new()).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok((State::new(), Revision(None)));
        }
        if !response.status().is_success() {
            return Err(failure(&name, response).await);
        }
        let Some(revision) = self.revision(&response) else {
            return Err(StoreError::Storage(format!("{name}: the response names no revision")));
        };
        let bytes =
            response.bytes().await.map_err(|e| StoreError::Storage(format!("{name}: reading the state: {e}")))?;
        return Ok(
            (
                State::from_json(
                    serde_json::from_slice(
                        &bytes,
                    ).map_err(|e| StoreError::Corrupt(ApplyError::Corrupt(e.to_string())))?,
                ).map_err(StoreError::Corrupt)?,
                Revision(Some(revision)),
            ),
        );
    }

    async fn lock(&self, holder: &str) -> Result<(), StoreError> {
        let name = format!("{}.lock", self.key);
        let condition = self.precondition(&Revision(None));
        let response = self.send(Method::PUT, &name, vec![condition], holder.as_bytes().to_vec()).await?;
        if rejected(response.status()) {
            let held = self.send(Method::GET, &name, Vec::new(), Vec::new()).await?;
            let held = held.text().await.unwrap_or_default();
            return Err(StoreError::Locked(format!("{}{name}: {held}", self.base)));
        }
        if !response.status().is_success() {
            return Err(failure(&name, response).await);
        }
        return Ok(());
    }

    async fn save(&self, state: &State, revision: &Revision) -> Result<Revision, StoreError> {
        let name = self.state_key();
        let headers = vec![self.precondition(revision), ("content-type".into(), "application/json".into())];
        let response = self.send(Method::PUT, &name, headers, encode(state)).await?;
        if rejected(response.status()) {
            return Err(StoreError::Conflict);
        }
        if !response.status().is_success() {
            return Err(failure(&name, response).await);
        }
        return Ok(Revision(self.revision(&response)));
    }

    async fn unlock(&self) -> Result<(), StoreError> {
        let name = format!("{}.lock", self.key);
        let response = self.send(Method::DELETE, &name, Vec::new(), Vec::new()).await?;
        if !response.status().is_success() && response.status() != StatusCode::NOT_FOUND {
            return Err(failure(&name, response).await);
        }
        return Ok(());
    }
}

fn signature(
    dialect: Dialect,
    config: &S3Config,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    payload_hash: &str,
    timestamp: &str,
) -> String {
    let date = &timestamp[..8];
    let mut headers = headers.to_vec();
    headers.sort();
    let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{}\n", v.trim())).collect();
    let signed: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
    let signed = signed.join(";");
    let canonical = format!("{method}\n{path}\n\n{canonical_headers}\n{signed}\n{payload_hash}");
    let scope = format!("{date}/{}/{}/{}", config.region, dialect.service(), dialect.request());
    let to_sign =
        format!("{}\n{timestamp}\n{scope}\n{}", dialect.algorithm(), hex(&Sha256::digest(canonical.as_bytes())));
    let prefix = match dialect {
        Dialect::Aws => "AWS4",
        Dialect::Gcs => "GOOG4",
    };
    let mut key = hmac(format!("{prefix}{}", config.secret_access_key).as_bytes(), date);
    for part in [config.region.as_str(), dialect.service(), dialect.request()] {
        key = hmac(&key, part);
    }
    return format!(
        "{} Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
        dialect.algorithm(),
        config.access_key_id,
        hex(&hmac(&key, &to_sign))
    );
}

fn timestamp(now: std::time::SystemTime) -> String {
    let secs = now.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 {
        mp + 3
    } else {
        mp - 9
    };
    let year = yoe + era * 400 + i64::from(month <= 2);
    return format!("{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60);
}
