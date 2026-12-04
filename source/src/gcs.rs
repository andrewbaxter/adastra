#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_object_names() {
        assert_eq!(encode_segment("a/b c.json"), "a%2Fb%20c.json");
    }

    #[test]
    fn parses_github_actions_external_account() {
        let auth =
            GcsAuth::from_json(
                br#"{
            "type": "external_account",
            "audience": "//iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/p/providers/gh",
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
            "token_url": "https://sts.googleapis.com/v1/token",
            "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/sa@p.iam.gserviceaccount.com:generateAccessToken",
            "credential_source": {"file": "/tmp/token", "format": {"type": "json", "subject_token_field_name": "value"}}
        }"#,
            ).unwrap();
        let GcsAuth::ExternalAccount(account) = auth else {
            panic!("{auth:?}");
        };
        assert_eq!(account.source, SubjectTokenSource::File {
            path: "/tmp/token".into(),
            json_field: Some("value".into()),
        });
        assert!(account.service_account_impersonation_url.is_some());
    }

    #[test]
    fn parses_impersonated_user() {
        let auth =
            GcsAuth::from_json(
                br#"{
            "type": "impersonated_service_account",
            "service_account_impersonation_url": "https://example/x:generateAccessToken",
            "source_credentials": {"type": "authorized_user", "client_id": "a", "client_secret": "b", "refresh_token": "c"}
        }"#,
            ).unwrap();
        assert!(matches!(auth, GcsAuth:: Impersonated {
            ref source,
            ..
        } if matches !(**source, GcsAuth::AuthorizedUser { .. })));
    }

    #[test]
    fn rejects_service_account_keys() {
        assert!(GcsAuth::from_json(br#"{"type": "service_account"}"#).is_err());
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
            failure,
            object_key,
        },
    },
    reqwest::{
        Method,
        StatusCode,
        Url,
    },
    serde::Deserialize,
    std::{
        collections::BTreeMap,
        fmt::Write,
        future::Future,
        pin::Pin,
        sync::Mutex,
        time::{
            Duration,
            Instant,
        },
    },
};

const EXPIRY_MARGIN: Duration = Duration::from_secs(300);
const IMPERSONATION_LIFETIME: Duration = Duration::from_secs(3600);
const OAUTH_URL: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const STS_URL: &str = "https://sts.googleapis.com/v1/token";

#[derive(Deserialize)]
struct CredentialFormat {
    #[serde(rename = "type")]
    kind: String,
    subject_token_field_name: Option<String>,
}

#[derive(Deserialize)]
struct CredentialsFile {
    audience: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    credential_source: Option<CredentialSourceFile>,
    #[serde(rename = "type")]
    kind: String,
    refresh_token: Option<String>,
    service_account_impersonation_url: Option<String>,
    source_credentials: Option<serde_json::Value>,
    subject_token_type: Option<String>,
    token_url: Option<String>,
    workforce_pool_user_project: Option<String>,
}

#[derive(Deserialize)]
struct CredentialSourceFile {
    environment_id: Option<String>,
    executable: Option<serde_json::Value>,
    file: Option<String>,
    format: Option<CredentialFormat>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    url: Option<String>,
}

fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    return out;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalAccount {
    pub audience: String,
    pub service_account_impersonation_url: Option<String>,
    pub source: SubjectTokenSource,
    pub subject_token_type: String,
    pub token_url: Option<String>,
    pub workforce_pool_user_project: Option<String>,
}

type Fetch<'a> = Pin<Box<dyn Future<Output = Result<(String, Duration), StoreError>> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GcsAuth {
    AccessToken(String),
    AuthorizedUser {
        client_id: String,
        client_secret: String,
        refresh_token: String,
    },
    ExternalAccount(ExternalAccount),
    Impersonated {
        source: Box<GcsAuth>,
        url: String,
    },
    Metadata,
}

impl GcsAuth {
    fn fetch<'a>(&'a self, client: &'a reqwest::Client) -> Fetch<'a> {
        return Box::pin(async move {
            match self {
                GcsAuth::AccessToken(token) => return Ok((token.clone(), Duration::MAX)),
                GcsAuth::Metadata => {
                    let host =
                        std::env::var("GCE_METADATA_HOST").unwrap_or_else(|_| "metadata.google.internal".into());
                    let url = format!("http://{host}/computeMetadata/v1/instance/service-accounts/default/token");
                    let response =
                        client
                            .get(&url)
                            .header("metadata-flavor", "Google")
                            .send()
                            .await
                            .map_err(
                                |e| storage(
                                    "no Google credentials were configured (GOOGLE_APPLICATION_CREDENTIALS or gcloud application default credentials) and the metadata server is unreachable",
                                    e,
                                ),
                            )?;
                    return oauth_token(&url, response).await;
                },
                GcsAuth::AuthorizedUser { client_id, client_secret, refresh_token } => {
                    let response =
                        client
                            .post(OAUTH_URL)
                            .form(
                                &[
                                    ("grant_type", "refresh_token"),
                                    ("client_id", client_id),
                                    ("client_secret", client_secret),
                                    ("refresh_token", refresh_token),
                                ],
                            )
                            .send()
                            .await
                            .map_err(|e| storage(OAUTH_URL, e))?;
                    return oauth_token(OAUTH_URL, response).await;
                },
                GcsAuth::ExternalAccount(account) => {
                    let subject = account.source.read(client).await?;
                    let url = account.token_url.as_deref().unwrap_or(STS_URL);
                    let options = account.workforce_pool_user_project.as_ref().map(|p| serde_json::json!({
                        "userProject": p
                    }).to_string());
                    let mut form =
                        vec![
                            ("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange"),
                            ("audience", account.audience.as_str()),
                            ("scope", SCOPE),
                            ("requested_token_type", "urn:ietf:params:oauth:token-type:access_token"),
                            ("subject_token_type", account.subject_token_type.as_str()),
                            ("subject_token", subject.as_str()),
                        ];
                    if let Some(options) = &options {
                        form.push(("options", options));
                    }
                    let response = client.post(url).form(&form).send().await.map_err(|e| storage(url, e))?;
                    let federated = oauth_token(url, response).await?;
                    return match &account.service_account_impersonation_url {
                        Some(url) => impersonate(client, url, &federated.0).await,
                        None => Ok(federated),
                    };
                },
                GcsAuth::Impersonated { source, url } => {
                    let (token, _) = source.fetch(client).await?;
                    return impersonate(client, url, &token).await;
                },
            }
        });
    }

    pub fn from_env() -> Result<GcsAuth, StoreError> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if let Some(path) = var("GOOGLE_APPLICATION_CREDENTIALS") {
            let json = std::fs::read(&path).map_err(|e| storage(&path, e))?;
            return GcsAuth::from_json(&json).map_err(|e| storage(&path, e));
        }
        let gcloud = match var("CLOUDSDK_CONFIG") {
            Some(dir) => Some(std::path::PathBuf::from(dir)),
            None if cfg!(windows) => var("APPDATA").map(|dir| std::path::Path::new(&dir).join("gcloud")),
            None => var("HOME").map(|home| std::path::Path::new(&home).join(".config/gcloud")),
        };
        if let Some(path) = gcloud.map(|dir| dir.join("application_default_credentials.json")) {
            match std::fs::read(&path) {
                Ok(json) => return GcsAuth::from_json(&json).map_err(|e| storage(path.display(), e)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => { },
                Err(e) => return Err(storage(path.display(), e)),
            }
        }
        return Ok(GcsAuth::Metadata);
    }

    fn from_file(file: CredentialsFile) -> Result<GcsAuth, StoreError> {
        let need = |v: Option<String>, name: &str| {
            v.ok_or_else(|| StoreError::Storage(format!("`{}` credentials have no `{name}`", file.kind)))
        };
        match file.kind.as_str() {
            "authorized_user" => {
                return Ok(GcsAuth::AuthorizedUser {
                    client_id: need(file.client_id.clone(), "client_id")?,
                    client_secret: need(file.client_secret.clone(), "client_secret")?,
                    refresh_token: need(file.refresh_token.clone(), "refresh_token")?,
                });
            },
            "external_account" => {
                let Some(source) = &file.credential_source else {
                    return Err(
                        StoreError::Storage("`external_account` credentials have no `credential_source`".into()),
                    );
                };
                if source.environment_id.is_some() || source.executable.is_some() {
                    return Err(
                        StoreError::Storage(
                            "only file and URL credential sources are supported for `external_account` credentials".into(),
                        ),
                    );
                }
                let json_field = match &source.format {
                    Some(f) if f.kind == "json" => Some(
                        need(f.subject_token_field_name.clone(), "subject_token_field_name")?,
                    ),
                    Some(f) if f.kind != "text" => {
                        return Err(StoreError::Storage(format!("unknown credential source format {:?}", f.kind)));
                    },
                    _ => None,
                };
                let source = match (&source.file, &source.url) {
                    (Some(path), None) => SubjectTokenSource::File {
                        path: path.into(),
                        json_field: json_field,
                    },
                    (None, Some(url)) => SubjectTokenSource::Url {
                        url: url.clone(),
                        headers: source.headers.clone(),
                        json_field: json_field,
                    },
                    _ => {
                        return Err(
                            StoreError::Storage("the credential source needs exactly one of `file` or `url`".into()),
                        );
                    },
                };
                return Ok(GcsAuth::ExternalAccount(ExternalAccount {
                    audience: need(file.audience.clone(), "audience")?,
                    subject_token_type: need(file.subject_token_type.clone(), "subject_token_type")?,
                    source: source,
                    token_url: file.token_url.clone(),
                    service_account_impersonation_url: file.service_account_impersonation_url.clone(),
                    workforce_pool_user_project: file.workforce_pool_user_project.clone(),
                }));
            },
            "impersonated_service_account" => {
                let Some(source) = file.source_credentials.clone() else {
                    return Err(
                        StoreError::Storage(
                            "`impersonated_service_account` credentials have no `source_credentials`".into(),
                        ),
                    );
                };
                let source = serde_json::from_value(source).map_err(|e| storage("parsing source credentials", e))?;
                return Ok(GcsAuth::Impersonated {
                    source: Box::new(GcsAuth::from_file(source)?),
                    url: need(file.service_account_impersonation_url.clone(), "service_account_impersonation_url")?,
                });
            },
            "service_account" => {
                return Err(
                    StoreError::Storage(
                        "service account keys aren't supported; use workload identity federation, impersonation, or the S3 store with an HMAC key".into(),
                    ),
                );
            },
            other => return Err(StoreError::Storage(format!("unknown Google credentials type {other:?}"))),
        }
    }

    pub fn from_json(json: &[u8]) -> Result<GcsAuth, StoreError> {
        let file: CredentialsFile =
            serde_json::from_slice(json).map_err(|e| storage("parsing Google credentials", e))?;
        return GcsAuth::from_file(file);
    }
}

pub struct GcsStore {
    auth: GcsAuth,
    bucket: String,
    client: reqwest::Client,
    endpoint: String,
    key: String,
    token: Mutex<Option<(String, Option<Instant>)>>,
}

impl GcsStore {
    pub async fn delete(&self) -> Result<(), StoreError> {
        return self.remove(&self.state_key()).await;
    }

    pub fn from_env(bucket: &str, key: impl IntoIterator<Item = impl AsRef<str>>) -> Result<GcsStore, StoreError> {
        return GcsStore::new(GcsAuth::from_env()?, bucket, key);
    }

    async fn get(&self, name: &str) -> Result<Option<(Option<String>, reqwest::Response)>, StoreError> {
        let url = Url::parse(&format!("{}?alt=media", self.object_url(name))).map_err(|e| storage(name, e))?;
        let response = self.send(Method::GET, url, None).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(failure(name, response).await);
        }
        let generation =
            response.headers().get("x-goog-generation").and_then(|v| v.to_str().ok()).map(str::to_string);
        return Ok(Some((generation, response)));
    }

    fn lock_key(&self) -> String {
        return format!("{}.lock", self.key);
    }

    pub fn new(
        auth: GcsAuth,
        bucket: &str,
        key: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<GcsStore, StoreError> {
        let key = object_key(key)?;
        if bucket.is_empty() || bucket.contains('/') {
            return Err(StoreError::Storage(format!("bucket name {bucket:?} is not valid")));
        }
        return Ok(GcsStore {
            auth: auth,
            bucket: bucket.to_string(),
            client: reqwest::Client::new(),
            endpoint: "https://storage.googleapis.com".into(),
            key: key,
            token: Mutex::new(None),
        });
    }

    fn object_url(&self, name: &str) -> String {
        return format!("{}/storage/v1/b/{}/o/{}", self.endpoint, encode_segment(&self.bucket), encode_segment(name));
    }

    async fn put(&self, name: &str, generation: &str, body: Vec<u8>) -> Result<Option<String>, StoreError> {
        let mut url =
            Url::parse(
                &format!("{}/upload/storage/v1/b/{}/o", self.endpoint, encode_segment(&self.bucket)),
            ).map_err(|e| storage(name, e))?;
        url
            .query_pairs_mut()
            .append_pair("uploadType", "media")
            .append_pair("name", name)
            .append_pair("ifGenerationMatch", generation);
        let response = self.send(Method::POST, url, Some(body)).await?;
        if response.status() == StatusCode::PRECONDITION_FAILED {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(failure(name, response).await);
        }
        let body = response.bytes().await.map_err(|e| storage(name, e))?;
        let object: ObjectResource = serde_json::from_slice(&body).map_err(|e| storage(name, e))?;
        return Ok(Some(object.generation));
    }

    async fn remove(&self, name: &str) -> Result<(), StoreError> {
        let url = Url::parse(&self.object_url(name)).map_err(|e| storage(name, e))?;
        let response = self.send(Method::DELETE, url, None).await?;
        if !response.status().is_success() && response.status() != StatusCode::NOT_FOUND {
            return Err(failure(name, response).await);
        }
        return Ok(());
    }

    async fn send(&self, method: Method, url: Url, body: Option<Vec<u8>>) -> Result<reqwest::Response, StoreError> {
        let mut request = self.client.request(method, url.clone()).bearer_auth(self.token().await?);
        if let Some(body) = body {
            request = request.header("content-type", "application/json").body(body);
        }
        return request.send().await.map_err(|e| storage(url, e));
    }

    fn state_key(&self) -> String {
        return format!("{}.json", self.key);
    }

    async fn token(&self) -> Result<String, StoreError> {
        if let Some((token, expiry)) = &*self.token.lock().unwrap() {
            if expiry.is_none_or(|e| Instant::now() < e) {
                return Ok(token.clone());
            }
        }
        let (token, lifetime) = self.auth.fetch(&self.client).await?;
        let expiry = Instant::now().checked_add(lifetime.saturating_sub(EXPIRY_MARGIN));
        *self.token.lock().unwrap() = Some((token.clone(), expiry));
        return Ok(token);
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> GcsStore {
        self.endpoint = endpoint.into().trim_end_matches('/').to_string();
        return self;
    }
}

impl StateStore for GcsStore {
    async fn load(&self) -> Result<(State, Revision), StoreError> {
        let name = self.state_key();
        let Some((generation, response)) = self.get(&name).await? else {
            return Ok((State::new(), Revision(None)));
        };
        let Some(generation) = generation else {
            return Err(StoreError::Storage(format!("{name}: the response names no generation")));
        };
        let bytes = response.bytes().await.map_err(|e| storage(format!("{name}: reading the state"), e))?;
        let json =
            serde_json::from_slice(&bytes).map_err(|e| StoreError::Corrupt(ApplyError::Corrupt(e.to_string())))?;
        return Ok((State::from_json(json).map_err(StoreError::Corrupt)?, Revision(Some(generation))));
    }

    async fn lock(&self, holder: &str) -> Result<(), StoreError> {
        let name = self.lock_key();
        if self.put(&name, "0", holder.as_bytes().to_vec()).await?.is_some() {
            return Ok(());
        }
        let held = match self.get(&name).await? {
            Some((_, response)) => response.text().await.unwrap_or_default(),
            None => String::new(),
        };
        return Err(StoreError::Locked(format!("gs://{}/{name}: {held}", self.bucket)));
    }

    async fn save(&self, state: &State, revision: &Revision) -> Result<Revision, StoreError> {
        let generation = revision.0.as_deref().unwrap_or("0");
        return match self.put(&self.state_key(), generation, encode(state)).await? {
            Some(generation) => Ok(Revision(Some(generation))),
            None => Err(StoreError::Conflict),
        };
    }

    async fn unlock(&self) -> Result<(), StoreError> {
        return self.remove(&self.lock_key()).await;
    }
}

async fn impersonate(client: &reqwest::Client, url: &str, token: &str) -> Result<(String, Duration), StoreError> {
    let body = serde_json::json!({
        "scope":[SCOPE],
        "lifetime": format !("{}s", IMPERSONATION_LIFETIME.as_secs()),
    });
    let response =
        client
            .post(url)
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| storage(url, e))?;
    if !response.status().is_success() {
        return Err(failure(url, response).await);
    }
    let body = response.bytes().await.map_err(|e| storage(url, e))?;
    let token: ImpersonatedToken = serde_json::from_slice(&body).map_err(|e| storage(url, e))?;
    return Ok((token.access_token, IMPERSONATION_LIFETIME));
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImpersonatedToken {
    access_token: String,
}

async fn oauth_token(url: &str, response: reqwest::Response) -> Result<(String, Duration), StoreError> {
    if !response.status().is_success() {
        return Err(failure(url, response).await);
    }
    let body = response.bytes().await.map_err(|e| storage(url, e))?;
    let token: OAuthToken = serde_json::from_slice(&body).map_err(|e| storage(url, e))?;
    return Ok((token.access_token, Duration::from_secs(token.expires_in.unwrap_or(3600))));
}

#[derive(Deserialize)]
struct OAuthToken {
    access_token: String,
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
struct ObjectResource {
    generation: String,
}

fn storage(context: impl std::fmt::Display, e: impl std::fmt::Display) -> StoreError {
    return StoreError::Storage(format!("{context}: {e}"));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubjectTokenSource {
    File {
        path: std::path::PathBuf,
        json_field: Option<String>,
    },
    Url {
        url: String,
        headers: BTreeMap<String, String>,
        json_field: Option<String>,
    },
}

impl SubjectTokenSource {
    async fn read(&self, client: &reqwest::Client) -> Result<String, StoreError> {
        let (context, text, json_field) = match self {
            SubjectTokenSource::File { path, json_field } => {
                let text = std::fs::read_to_string(path).map_err(|e| storage(path.display(), e))?;
                (path.display().to_string(), text, json_field)
            },
            SubjectTokenSource::Url { url, headers, json_field } => {
                let mut request = client.get(url);
                for (k, v) in headers {
                    request = request.header(k, v);
                }
                let response = request.send().await.map_err(|e| storage(url, e))?;
                if !response.status().is_success() {
                    return Err(failure(url, response).await);
                }
                (url.clone(), response.text().await.map_err(|e| storage(url, e))?, json_field)
            },
        };
        let token = match json_field {
            Some(field) => {
                let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| storage(&context, e))?;
                json
                    .get(field)
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| StoreError::Storage(format!("{context}: no string field {field:?}")))?
                    .to_string()
            },
            None => text.trim().to_string(),
        };
        if token.is_empty() {
            return Err(StoreError::Storage(format!("{context}: the subject token is empty")));
        }
        return Ok(token);
    }
}
