use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::app::brand::SERVICE_BASE_URL;

pub const ORANGE_BASE_URL: &str = SERVICE_BASE_URL;
pub const ORANGE_API_PREFIX: &str = "/api/v1";
const USER_AGENT: &str = "CodexAppManager/0.5 OrangeAPI";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrangeProxy {
    System,
    Direct,
    Custom(String),
}

impl OrangeProxy {
    pub(crate) fn configure(
        self,
        builder: reqwest::ClientBuilder,
    ) -> Result<reqwest::ClientBuilder, OrangeError> {
        Ok(match self {
            Self::System => builder,
            Self::Direct => builder.no_proxy(),
            Self::Custom(url) => builder
                .no_proxy()
                .proxy(reqwest::Proxy::all(url).map_err(|_| OrangeError::Network)?),
        })
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum OrangeError {
    #[error("API service authentication failed")]
    Unauthorized,
    #[error("API service request was forbidden")]
    Forbidden,
    #[error("API service request was rate limited")]
    RateLimited,
    #[error("API service requires payment")]
    PaymentRequired,
    #[error("This service does not support submission writing")]
    SubmissionUnsupported,
    #[error("This group's upstream model catalog is temporarily unavailable")]
    CatalogUnavailable,
    #[error("API service request timed out")]
    Timeout,
    #[error("API service is unreachable")]
    Network,
    #[error("API service returned an invalid response")]
    InvalidResponse,
    #[error("API service rejected the request")]
    ApiRejected,
    #[error("API service requires two-step verification")]
    TwoFactorUnsupported,
    #[error("API service requires Turnstile verification")]
    TurnstileUnsupported,
    #[error("API service credentials are unavailable")]
    CredentialStore,
    #[error("API service session is signed out")]
    SignedOut,
    #[error("API service key is unavailable")]
    KeyUnavailable,
    #[error("The selected GPT Image model is no longer available for this key")]
    ModelUnavailable,
    #[error("The image service declined the request during content moderation")]
    ImageModerated,
    #[error("The image service requires payment")]
    ImagePaymentRequired,
    #[error("The image service is temporarily unavailable")]
    ImageServiceUnavailable,
    #[error("Image generation succeeded but the generated image could not be downloaded")]
    ImageDownloadFailed,
    #[error("API service configuration could not be persisted")]
    Persistence,
    #[error("this operation is not supported on the current platform")]
    UnsupportedPlatform,
}

impl OrangeError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized => "orange_invalid_credentials",
            Self::Forbidden => "orange_forbidden",
            Self::RateLimited => "orange_rate_limited",
            Self::PaymentRequired => "orange_payment_required",
            Self::SubmissionUnsupported => "submission_ai_unsupported",
            Self::CatalogUnavailable => "submission_ai_catalog_unavailable",
            Self::Timeout => "orange_timeout",
            Self::Network => "orange_network",
            Self::InvalidResponse => "orange_invalid_response",
            Self::ApiRejected => "orange_api_rejected",
            Self::TwoFactorUnsupported => "orange_2fa_unsupported",
            Self::TurnstileUnsupported => "orange_turnstile_unsupported",
            Self::CredentialStore => "orange_credential_store",
            Self::SignedOut => "orange_signed_out",
            Self::KeyUnavailable => "orange_key_unavailable",
            Self::ModelUnavailable => "orange_model_unavailable",
            Self::ImageModerated => "orange_image_moderated",
            Self::ImagePaymentRequired => "orange_image_payment_required",
            Self::ImageServiceUnavailable => "orange_image_service_unavailable",
            Self::ImageDownloadFailed => "orange_image_download_failed",
            Self::Persistence => "orange_persistence",
            Self::UnsupportedPlatform => "unsupported_platform",
        }
    }
}

#[derive(Debug, Deserialize)]
struct ApiEnvelope<T> {
    code: i64,
    #[allow(dead_code)]
    message: Option<String>,
    data: Option<T>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PublicSettings {
    #[serde(default)]
    pub turnstile_enabled: bool,
    #[serde(default)]
    pub site_name: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct OrangeUser {
    pub email: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    #[allow(dead_code)]
    pub token_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct AuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<u64>,
    #[allow(dead_code)]
    pub token_type: Option<String>,
    pub user: OrangeUser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    Authenticated(AuthTokens),
    RequiresTwoFactor,
}

#[derive(Debug, Deserialize)]
struct LoginData {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    token_type: Option<String>,
    user: Option<OrangeUser>,
    #[serde(default)]
    requires_2fa: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawGroup {
    pub id: Option<u64>,
    pub name: String,
    pub platform: String,
    pub status: String,
    pub allow_image_generation: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawApiKey {
    pub id: u64,
    pub group_id: Option<u64>,
    pub key: String,
    pub name: String,
    pub status: String,
    pub quota: f64,
    pub quota_used: f64,
    pub expires_at: Option<String>,
    pub created_at: String,
    pub group: Option<RawGroup>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KeyPage {
    #[serde(default)]
    pub items: Vec<RawApiKey>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
    pub pages: u32,
}

#[derive(Clone)]
pub struct OrangeApiClient {
    base_url: String,
    client: Client,
    submission_writes: Client,
    pub(crate) supports_submission_ai: bool,
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct DirectoryEditor {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) email: String,
    #[serde(default)]
    pub(crate) platform: String,
    #[serde(default)]
    pub(crate) section: String,
    #[serde(default)]
    pub(crate) note: String,
    #[serde(default)]
    pub(crate) audience: String,
    #[serde(default)]
    pub(crate) category: String,
    #[serde(skip_serializing)]
    pub(crate) active: bool,
    #[serde(default, skip_serializing)]
    pub(crate) intake_method: String,
    #[serde(skip)]
    pub(crate) malformed: bool,
}

impl OrangeApiClient {
    pub(crate) fn service_origin(&self) -> Result<String, OrangeError> {
        reqwest::Url::parse(&self.base_url)
            .map(|url| url.origin().ascii_serialization())
            .map_err(|_| OrangeError::InvalidResponse)
    }

    pub(crate) async fn submission_ai_groups(
        &self,
        token: &str,
    ) -> Result<Vec<RawGroup>, OrangeError> {
        self.decode(
            self.client
                .get(self.url("/groups/available"))
                .bearer_auth(token)
                .send()
                .await,
        )
        .await
    }

    pub(crate) async fn create_submission_key(
        &self,
        token: &str,
        group: u64,
        intent: &str,
    ) -> Result<u64, OrangeError> {
        #[derive(Deserialize)]
        struct Created {
            id: u64,
        }
        let response = self
            .submission_writes
            .post(self.url("/keys"))
            .bearer_auth(token)
            .header("Idempotency-Key", intent)
            .json(&serde_json::json!({"name": "gpt", "group_id": group}))
            .send()
            .await;
        self.decode::<Created>(response)
            .await
            .map(|created| created.id)
    }

    pub(crate) async fn submission_creative(
        &self,
        token: &str,
        payload: &serde_json::Value,
    ) -> Result<super::orange_session::submission_ai::CreativeResult, OrangeError> {
        let response = self
            .submission_writes
            .post(self.url("/studio/generate"))
            .bearer_auth(token)
            // Studio allows 180s upstream and 10s for archiving after model resolution.
            .timeout(Duration::from_secs(240))
            .json(payload)
            .send()
            .await
            .map_err(classify_transport)?;
        if response.status() == StatusCode::PAYMENT_REQUIRED {
            return Err(OrangeError::PaymentRequired);
        }
        self.decode(Ok(response)).await
    }

    pub async fn submission_editors(&self, token: &str) -> Result<Vec<DirectoryEditor>, OrangeError> {
        Ok(self.directory_rows(token).await?.into_iter()
            .filter(|item| item.active && item.intake_method == "direct" && !item.email.trim().is_empty())
            .collect())
    }
    async fn directory_rows(&self, token: &str) -> Result<Vec<DirectoryEditor>, OrangeError> {
        // The website's editors endpoint is a complete, non-paginated array.
        // A missing or null array must never look like a successful empty directory.
        #[derive(Deserialize)]
        struct Directory { editors: Vec<serde_json::Value> }
        let response = self.client.get(self.url("/studio/submission/editors")).bearer_auth(token).send().await;
        let data: Directory = self.decode(response).await?;
        Ok(data.editors.into_iter().map(|value| {
            serde_json::from_value(value.clone()).unwrap_or_else(|_| DirectoryEditor {
                id:value.get("id").and_then(|v|v.as_i64()).unwrap_or(0),
                email:value.get("email").and_then(|v|v.as_str()).unwrap_or("").into(),
                name:value.get("name").and_then(|v|v.as_str()).unwrap_or("").into(),
                malformed:true,..Default::default()
            })
        }).collect())
    }
    pub async fn scoped_directory(&self, token: &str) -> Result<(String,Vec<DirectoryEditor>), OrangeError> {
        #[derive(Deserialize)]
        struct UserIdentity { id: i64 }
        let response = self.client.get(self.url("/user/profile")).bearer_auth(token).send().await;
        let identity:UserIdentity = self.decode(response).await?;
        if identity.id <= 0 { return Err(OrangeError::InvalidResponse); }
        Ok((format!("{}#{}",self.base_url,identity.id),self.directory_rows(token).await?))
    }
    pub fn new(proxy: OrangeProxy) -> Result<Self, OrangeError> {
        Self::build(ORANGE_BASE_URL.to_string(), ORANGE_BASE_URL, proxy)
    }

    #[cfg(test)]
    pub fn for_test(base_url: String) -> Self {
        Self::build(base_url, "https://tomato.beinai.cc", OrangeProxy::Direct).expect("test client")
    }

    fn build(base_url: String, deployment: &str, proxy: OrangeProxy) -> Result<Self, OrangeError> {
        let builder = || {
            Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .user_agent(USER_AGENT)
        };
        let client = proxy
            .clone()
            .configure(builder())?
            .build()
            .map_err(|_| OrangeError::Network)?;
        let submission_writes = proxy
            .configure(
                builder()
                    .retry(reqwest::retry::never())
                    .redirect(reqwest::redirect::Policy::none()),
            )?
            .build()
            .map_err(|_| OrangeError::Network)?;
        Ok(Self {
            base_url,
            client,
            submission_writes,
            supports_submission_ai: deployment == "https://tomato.beinai.cc",
        })
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}{}{}",
            self.base_url.trim_end_matches('/'),
            ORANGE_API_PREFIX,
            path
        )
    }

    async fn decode<T: DeserializeOwned>(
        &self,
        response: Result<reqwest::Response, reqwest::Error>,
    ) -> Result<T, OrangeError> {
        let response = response.map_err(classify_transport)?;
        match response.status() {
            StatusCode::UNAUTHORIZED => return Err(OrangeError::Unauthorized),
            StatusCode::FORBIDDEN => return Err(OrangeError::Forbidden),
            StatusCode::TOO_MANY_REQUESTS => return Err(OrangeError::RateLimited),
            status if !status.is_success() => return Err(OrangeError::ApiRejected),
            _ => {}
        }
        let envelope: ApiEnvelope<T> = response
            .json()
            .await
            .map_err(|_| OrangeError::InvalidResponse)?;
        if envelope.code != 0 {
            return Err(OrangeError::ApiRejected);
        }
        envelope.data.ok_or(OrangeError::InvalidResponse)
    }

    pub async fn public_settings(&self) -> Result<PublicSettings, OrangeError> {
        self.decode(self.client.get(self.url("/settings/public")).send().await)
            .await
    }

    pub async fn login(&self, email: &str, password: &str) -> Result<LoginOutcome, OrangeError> {
        #[derive(Serialize)]
        struct LoginRequest<'a> {
            email: &'a str,
            password: &'a str,
        }
        let data: LoginData = self
            .decode(
                self.client
                    .post(self.url("/auth/login"))
                    .json(&LoginRequest { email, password })
                    .send()
                    .await,
            )
            .await?;
        if data.requires_2fa {
            return Ok(LoginOutcome::RequiresTwoFactor);
        }
        let (Some(access_token), Some(user)) = (data.access_token, data.user) else {
            return Err(OrangeError::InvalidResponse);
        };
        Ok(LoginOutcome::Authenticated(AuthTokens {
            access_token,
            refresh_token: data.refresh_token,
            expires_in: data.expires_in,
            token_type: data.token_type,
            user,
        }))
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<TokenPair, OrangeError> {
        #[derive(Serialize)]
        struct RefreshRequest<'a> {
            refresh_token: &'a str,
        }
        self.decode(
            self.client
                .post(self.url("/auth/refresh"))
                .json(&RefreshRequest { refresh_token })
                .send()
                .await,
        )
        .await
    }

    pub async fn logout(&self, refresh_token: &str) -> Result<(), OrangeError> {
        #[derive(Serialize)]
        struct LogoutRequest<'a> {
            refresh_token: &'a str,
        }
        let _: serde_json::Value = self
            .decode(
                self.client
                    .post(self.url("/auth/logout"))
                    .json(&LogoutRequest { refresh_token })
                    .send()
                    .await,
            )
            .await?;
        Ok(())
    }

    pub async fn key_page(&self, access_token: &str, page: u32) -> Result<KeyPage, OrangeError> {
        self.decode(
            self.client
                .get(self.url("/keys"))
                .bearer_auth(access_token)
                .query(&[
                    ("page", page.to_string()),
                    ("page_size", "50".into()),
                    ("sort_by", "created_at".into()),
                    ("sort_order", "desc".into()),
                ])
                .send()
                .await,
        )
        .await
    }

    pub async fn key_by_id(&self, access_token: &str, id: u64) -> Result<RawApiKey, OrangeError> {
        let response = self
            .client
            .get(self.url(&format!("/keys/{id}")))
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(classify_transport)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(OrangeError::KeyUnavailable);
        }
        self.decode(Ok(response)).await
    }

    pub async fn key_models(
        &self,
        access_token: &str,
        key_id: u64,
    ) -> Result<Vec<String>, OrangeError> {
        self.discover_key_models(access_token, key_id, false).await
    }

    pub(crate) async fn discover_key_models(
        &self,
        access_token: &str,
        key_id: u64,
        skip_unavailable: bool,
    ) -> Result<Vec<String>, OrangeError> {
        let response = self
            .client
            .get(self.url(&format!("/studio/keys/{key_id}/models")))
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(classify_transport)?;
        // Studio returns 400 for unschedulable groups, 404 for removed keys and
        // 403 for routes the current key cannot access. Other failures are not an empty catalogue.
        if skip_unavailable && response.status() == StatusCode::BAD_GATEWAY {
            return Err(OrangeError::CatalogUnavailable);
        }
        if skip_unavailable
            && matches!(
                response.status(),
                StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            )
        {
            return Ok(Vec::new());
        }
        let mut models: Vec<String> = self.decode(Ok(response)).await?;
        models = models
            .into_iter()
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        models.sort();
        models.dedup();
        Ok(models)
    }
}

fn classify_transport(error: reqwest::Error) -> OrangeError {
    if error.is_timeout() {
        OrangeError::Timeout
    } else if error.is_connect() {
        OrangeError::Network
    } else {
        OrangeError::InvalidResponse
    }
}

#[cfg(test)]
mod tests {
    use httpmock::prelude::*;

    use super::*;

    #[tokio::test]
    async fn submission_writes_reject_redirects_without_forwarding_manuscripts() {
        let platform = MockServer::start_async().await;
        let other = MockServer::start_async().await;
        let forwarded = other
            .mock_async(|when, then| {
                when.method(POST);
                then.status(200);
            })
            .await;
        let redirect = platform
            .mock_async(|when, then| {
                when.method(POST);
                then.status(307).header("location", other.url("/other"));
            })
            .await;
        let api = OrangeApiClient::for_test(platform.base_url());
        assert!(api
            .create_submission_key("fixture", 3, "sample-intent")
            .await
            .is_err());
        assert!(api
            .submission_creative("fixture", &serde_json::json!({"content":"sample"}))
            .await
            .is_err());
        redirect.assert_calls_async(2).await;
        forwarded.assert_calls_async(0).await;
    }

    #[tokio::test]
    async fn login_posts_expected_body_and_unwraps_envelope() {
        let server = MockServer::start_async().await;
        let login = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path("/api/v1/auth/login")
                    .json_body_obj(&serde_json::json!({"email":"a@b.test","password":"pw"}));
                then.status(200).json_body_obj(&serde_json::json!({
                    "code": 0,
                    "message": "success",
                    "data": {
                        "access_token": "access",
                        "refresh_token": "refresh",
                        "expires_in": 3600,
                        "token_type": "Bearer",
                        "user": {"email":"a@b.test"}
                    }
                }));
            })
            .await;
        let client = OrangeApiClient::for_test(server.base_url());
        let result = client.login("a@b.test", "pw").await.unwrap();
        let LoginOutcome::Authenticated(tokens) = result else {
            panic!("expected tokens")
        };
        assert_eq!(tokens.refresh_token.as_deref(), Some("refresh"));
        login.assert_async().await;
    }

    #[tokio::test]
    async fn public_settings_and_two_factor_login_follow_the_service_contract() {
        let server = MockServer::start_async().await;
        let settings = server
            .mock_async(|when, then| {
                when.method(GET).path("/api/v1/settings/public");
                then.status(200).json_body_obj(&serde_json::json!({
                    "code": 0,
                    "message": "success",
                    "data": {"turnstile_enabled": true, "site_name": "Cylon API"}
                }));
            })
            .await;
        let login = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path("/api/v1/auth/login")
                    .json_body_obj(&serde_json::json!({"email":"a@b.test","password":"pw"}));
                then.status(200).json_body_obj(&serde_json::json!({
                    "code": 0,
                    "message": "success",
                    "data": {"requires_2fa": true}
                }));
            })
            .await;
        let client = OrangeApiClient::for_test(server.base_url());

        let public = client.public_settings().await.unwrap();
        assert!(public.turnstile_enabled);
        assert_eq!(public.site_name, "Cylon API");
        assert_eq!(
            client.login("a@b.test", "pw").await.unwrap(),
            LoginOutcome::RequiresTwoFactor
        );
        settings.assert_async().await;
        login.assert_async().await;
    }

    #[tokio::test]
    async fn refresh_and_logout_post_the_refresh_token() {
        let server = MockServer::start_async().await;
        let refresh = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path("/api/v1/auth/refresh")
                    .json_body_obj(&serde_json::json!({"refresh_token":"old-refresh"}));
                then.status(200).json_body_obj(&serde_json::json!({
                    "code": 0,
                    "message": "success",
                    "data": {
                        "access_token": "new-access",
                        "refresh_token": "new-refresh",
                        "expires_in": 3600,
                        "token_type": "Bearer"
                    }
                }));
            })
            .await;
        let logout = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path("/api/v1/auth/logout")
                    .json_body_obj(&serde_json::json!({"refresh_token":"new-refresh"}));
                then.status(200).json_body_obj(&serde_json::json!({
                    "code": 0,
                    "message": "success",
                    "data": {"message": "Logged out successfully"}
                }));
            })
            .await;
        let client = OrangeApiClient::for_test(server.base_url());

        let tokens = client.refresh("old-refresh").await.unwrap();
        assert_eq!(tokens.access_token, "new-access");
        assert_eq!(tokens.refresh_token, "new-refresh");
        client.logout(&tokens.refresh_token).await.unwrap();
        refresh.assert_async().await;
        logout.assert_async().await;
    }

    #[tokio::test]
    async fn key_page_uses_the_orangeapi_sort_contract() {
        let server = MockServer::start_async().await;
        let request = server
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/api/v1/keys")
                    .header("authorization", "Bearer access")
                    .query_param("page", "2")
                    .query_param("page_size", "50")
                    .query_param("sort_by", "created_at")
                    .query_param("sort_order", "desc");
                then.status(200).json_body_obj(&serde_json::json!({
                    "code": 0,
                    "data": {"items": [], "total": 0, "page": 2, "page_size": 50, "pages": 2}
                }));
            })
            .await;
        let client = OrangeApiClient::for_test(server.base_url());
        client.key_page("access", 2).await.unwrap();
        request.assert_async().await;
    }

    #[tokio::test]
    async fn errors_are_classified_without_echoing_response_bodies() {
        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/api/v1/settings/public");
                then.status(429).body("sk-secret-must-not-escape");
            })
            .await;
        let error = OrangeApiClient::for_test(server.base_url())
            .public_settings()
            .await
            .unwrap_err();
        assert_eq!(error, OrangeError::RateLimited);
        assert!(!error.to_string().contains("sk-secret"));
    }

    #[tokio::test]
    async fn rejects_nonzero_and_malformed_success_envelopes() {
        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/api/v1/settings/public");
                then.status(200).json_body_obj(&serde_json::json!({
                    "code": 123,
                    "message": "rejected",
                    "data": {"turnstile_enabled": false}
                }));
            })
            .await;
        let client = OrangeApiClient::for_test(server.base_url());
        assert_eq!(
            client.public_settings().await.unwrap_err(),
            OrangeError::ApiRejected
        );

        let malformed_server = MockServer::start_async().await;
        malformed_server
            .mock_async(|when, then| {
                when.method(GET).path("/api/v1/settings/public");
                then.status(200).body("not-json");
            })
            .await;
        assert_eq!(
            OrangeApiClient::for_test(malformed_server.base_url())
                .public_settings()
                .await
                .unwrap_err(),
            OrangeError::InvalidResponse
        );
    }
}
