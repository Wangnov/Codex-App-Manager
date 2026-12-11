use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{multipart, Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::app::brand::{CANVAS_BASE_URL, SERVICE_BASE_URL};
use crate::app::orange_api::{OrangeError, OrangeProxy};

pub(super) const MAX_IMAGE: usize = 32 * 1024 * 1024;
pub(super) const MAX_REFERENCE_IMAGES: usize = 16;
const MAX_COVER: usize = 8 * 1024 * 1024;
const MAX_PROMPT_CHARS: usize = 32_000;
const REFERENCE_EDIT_CONTEXT: &str = "Use the attached images as visual references, numbered from Image 1 in upload order. Follow the requested changes below and preserve other visual details.\n\n";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptItem {
    id: String,
    title: String,
    prompt: String,
    category: String,
    #[serde(default, deserialize_with = "nullable_list")]
    tags: Vec<String>,
    cover_url: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct PromptPage {
    #[serde(default, deserialize_with = "nullable_list")]
    items: Vec<PromptItem>,
    #[serde(default, deserialize_with = "nullable_list")]
    categories: Vec<String>,
    total: u64,
}

fn nullable_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedImage {
    data_url: String,
}

pub struct ImageStudio {
    service: String,
    canvas: String,
    client: Client,
}

impl ImageStudio {
    pub fn new(proxy: OrangeProxy) -> Result<Self, OrangeError> {
        Self::build(SERVICE_BASE_URL, CANVAS_BASE_URL, proxy)
    }

    #[cfg(test)]
    fn for_test(root: &str) -> Self {
        Self::build(root, root, OrangeProxy::Direct).unwrap()
    }

    fn build(service: &str, canvas: &str, proxy: OrangeProxy) -> Result<Self, OrangeError> {
        let builder = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none());
        let client = proxy.configure(builder)?.build().map_err(transport)?;
        Ok(Self {
            service: service.into(),
            canvas: canvas.into(),
            client,
        })
    }

    pub async fn prompts(
        &self,
        keyword: &str,
        category: &str,
        page: u32,
        page_size: u32,
    ) -> Result<PromptPage, OrangeError> {
        #[derive(Deserialize)]
        struct Envelope {
            code: i64,
            data: Option<PromptPage>,
        }
        if !(1..=100_000).contains(&page)
            || !(1..=50).contains(&page_size)
            || keyword.chars().count() > 256
            || category.len() > 256
        {
            return Err(OrangeError::ApiRejected);
        }
        let mut request = self
            .client
            .get(format!("{}/api/prompts", self.canvas))
            .query(&[("page", page), ("pageSize", page_size)])
            .query(&[("includeTags", "false")]);
        if !keyword.trim().is_empty() {
            request = request.query(&[("keyword", keyword.trim())]);
        }
        if !category.trim().is_empty() && category != "全部" {
            request = request.query(&[("category", category.trim())]);
        }
        let bytes = limited_response(request.send().await, 4 * 1024 * 1024).await?;
        let envelope: Envelope =
            serde_json::from_slice(&bytes).map_err(|_| OrangeError::InvalidResponse)?;
        if envelope.code != 0 {
            return Err(OrangeError::ApiRejected);
        }
        let mut data = envelope.data.ok_or(OrangeError::InvalidResponse)?;
        if data.items.len() > page_size as usize {
            return Err(OrangeError::InvalidResponse);
        }
        for item in &mut data.items {
            item.cover_url = item
                .cover_url
                .take()
                .and_then(|raw| public_cover(&raw))
                .map(String::from);
        }
        Ok(data)
    }

    pub async fn models(&self, key: &str) -> Result<Vec<String>, OrangeError> {
        #[derive(Deserialize)]
        struct Model {
            id: String,
        }
        #[derive(Deserialize)]
        struct Models {
            data: Vec<Model>,
        }
        // The plain gateway catalogue reflects this key's group and model allowlist.
        // Codex client negotiation would return a text-only model manifest.
        let request = self
            .client
            .get(format!("{}/v1/models", self.service))
            .bearer_auth(key);
        let bytes = limited_response(request.send().await, 2 * 1024 * 1024).await?;
        let catalogue: Models =
            serde_json::from_slice(&bytes).map_err(|_| OrangeError::InvalidResponse)?;
        let mut models: Vec<_> = catalogue
            .data
            .into_iter()
            .map(|model| model.id)
            .filter(|id| is_gpt_image_model(id))
            .collect();
        models.sort_unstable();
        models.dedup();
        Ok(models)
    }

    pub async fn cover(&self, raw: &str) -> Result<String, OrangeError> {
        let url = public_cover(raw).ok_or(OrangeError::InvalidResponse)?;
        let mut response = self
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(transport)?;
        // GitHub user-attachments are delivered through a signed, short-lived CDN URL.
        if url.host_str() == Some("github.com") && response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|header| header.to_str().ok())
                .and_then(https_media_url)
                .filter(|url| {
                    matches!(
                        url.host_str(),
                        Some(
                            "user-images.githubusercontent.com"
                                | "private-user-images.githubusercontent.com"
                                | "github-production-user-asset-6210df.s3.amazonaws.com"
                        )
                    )
                })
                .ok_or(OrangeError::InvalidResponse)?;
            response = self.client.get(location).send().await.map_err(transport)?;
        }
        let bytes = limited_response(Ok(response), MAX_COVER).await?;
        raster_data_url(&bytes)
    }

    pub async fn generate(
        &self,
        key: &str,
        prompt: &str,
        model: &str,
        size: &str,
        quality: &str,
        reference_images: &[String],
    ) -> Result<GeneratedImage, OrangeError> {
        #[derive(Deserialize)]
        struct Generation {
            data: Vec<Image>,
        }
        #[derive(Deserialize)]
        struct Image {
            b64_json: Option<String>,
            url: Option<String>,
        }

        validate_generation(prompt, model, size, quality)?;
        let request = if !reference_images.is_empty() {
            if reference_images.len() > MAX_REFERENCE_IMAGES {
                return Err(OrangeError::ApiRejected);
            }
            let mut form = multipart::Form::new()
                .text("model", model.to_owned())
                .text("prompt", reference_edit_prompt(prompt))
                .text("size", size.to_owned())
                .text("quality", quality.to_owned())
                .text("n", "1");
            let multiple = reference_images.len() > 1;
            let mut remaining = MAX_IMAGE;
            for (index, reference) in reference_images.iter().enumerate() {
                let part = reference_part(reference, multiple.then_some(index + 1), &mut remaining)?;
                form = form.part(if multiple { "image[]" } else { "image" }, part);
            }
            self.client
                .post(format!("{}/v1/images/edits", self.service))
                .multipart(form)
        } else {
            self.client.post(format!("{}/v1/images/generations", self.service))
                .json(&serde_json::json!({"model":model,"prompt":prompt.trim(),"size":size,"quality":quality,"n":1}))
        };
        if !self.models(key).await?.iter().any(|id| id == model) {
            return Err(OrangeError::ModelUnavailable);
        }
        let response = request
            .timeout(Duration::from_secs(600))
            .bearer_auth(key)
            .send()
            .await
            .map_err(transport)?;
        if !response.status().is_success() {
            return Err(generation_rejection(response).await);
        }
        let bytes = limited_body(response, MAX_IMAGE.div_ceil(3) * 4 + 1024 * 1024).await?;
        let result: Generation =
            serde_json::from_slice(&bytes).map_err(|_| OrangeError::InvalidResponse)?;
        let [image] = result.data.as_slice() else {
            return Err(OrangeError::InvalidResponse);
        };
        let inline = image.b64_json.as_deref().filter(|value| !value.is_empty())
            .or_else(|| image.url.as_deref().filter(|url| url.starts_with("data:")));
        let image = if let Some(value) = inline {
            generated_inline_image(value)?
        } else {
            let url = image
                .url
                .as_deref()
                .and_then(|raw| generated_image_url(raw, &self.service))
                .ok_or(OrangeError::InvalidResponse)?;
            let bytes = limited_response(self.client.get(url).send().await, MAX_IMAGE)
                .await.map_err(|_| OrangeError::ImageDownloadFailed)?;
            raster_data_url(&bytes).map_err(|_| OrangeError::ImageDownloadFailed)?
        };
        Ok(GeneratedImage { data_url: image })
    }
}

fn is_gpt_image_model(id: &str) -> bool {
    if !super::codex_model_config::valid_model_id(id) {
        return false;
    }
    let Some(suffix) = id.strip_prefix("gpt-image-") else {
        return false;
    };
    let mut segments = suffix.split('-');
    let version = segments.next().unwrap_or_default();
    let numeric_version = version
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    numeric_version
        && segments.all(|tag| {
            !tag.is_empty()
                && tag.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn reference_edit_prompt(prompt: &str) -> String {
    let prompt = prompt.trim();
    // The gateway limit also applies to the final edit prompt. Prefer the user's full text.
    if prompt.chars().count() + REFERENCE_EDIT_CONTEXT.chars().count() > MAX_PROMPT_CHARS {
        return prompt.to_owned();
    }
    format!("{REFERENCE_EDIT_CONTEXT}{prompt}")
}

fn validate_generation(
    prompt: &str,
    model: &str,
    size: &str,
    quality: &str,
) -> Result<(), OrangeError> {
    if prompt.trim().is_empty()
        || prompt.chars().count() > MAX_PROMPT_CHARS
        || !is_gpt_image_model(model)
        || !matches!(size, "auto" | "1024x1024" | "1536x1024" | "1024x1536")
        || !matches!(quality, "auto" | "low" | "medium" | "high")
    {
        return Err(OrangeError::ApiRejected);
    }
    Ok(())
}

fn transport(error: reqwest::Error) -> OrangeError {
    if error.is_timeout() {
        OrangeError::Timeout
    } else {
        OrangeError::Network
    }
}

async fn limited_response(
    response: Result<Response, reqwest::Error>,
    limit: usize,
) -> Result<Vec<u8>, OrangeError> {
    let response = response.map_err(transport)?;
    match response.status() {
        StatusCode::UNAUTHORIZED => return Err(OrangeError::Unauthorized),
        StatusCode::FORBIDDEN => return Err(OrangeError::Forbidden),
        StatusCode::TOO_MANY_REQUESTS => return Err(OrangeError::RateLimited),
        status if !status.is_success() => return Err(OrangeError::ApiRejected),
        _ => {}
    }
    limited_body(response, limit).await
}

async fn generation_rejection(response: Response) -> OrangeError {
    let status = response.status();
    if matches!(status, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::UNPROCESSABLE_ENTITY) {
        // Only a known structured provider code reaches the UI. Messages and
        // error bodies can contain the submitted prompt or account information.
        if let Ok(body) = limited_body(response, 64 * 1024).await {
            if let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&body) {
                if matches!(payload.pointer("/error/code").and_then(|value| value.as_str()),
                            Some("moderation_blocked" | "content_policy_violation" | "content_filter")) {
                    return OrangeError::ImageModerated;
                }
            }
        }
    }
    match status {
        StatusCode::UNAUTHORIZED => OrangeError::Unauthorized,
        StatusCode::FORBIDDEN => OrangeError::Forbidden,
        StatusCode::PAYMENT_REQUIRED => OrangeError::ImagePaymentRequired,
        StatusCode::TOO_MANY_REQUESTS => OrangeError::RateLimited,
        status if status.is_server_error() => OrangeError::ImageServiceUnavailable,
        _ => OrangeError::ApiRejected,
    }
}

async fn limited_body(mut response: Response, limit: usize) -> Result<Vec<u8>, OrangeError> {
    if response
        .content_length()
        .is_some_and(|bytes| bytes > limit as u64)
    {
        return Err(OrangeError::InvalidResponse);
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.len() > limit - data.len() {
            return Err(OrangeError::InvalidResponse);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

fn https_media_url(raw: &str) -> Option<Url> {
    if raw.len() > 8192 || raw.contains('\\') || raw.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn public_cover(raw: &str) -> Option<Url> {
    let url = https_media_url(raw)?;
    let path = url.path();
    let host = url.host_str()?;
    if url.query().is_some()
        && !(host == "pbs.twimg.com"
            && url.query_pairs().all(|(key, value)| {
                matches!(key.as_ref(), "format" | "name")
                    && matches!(
                        value.as_ref(),
                        "jpg"
                            | "jpeg"
                            | "png"
                            | "webp"
                            | "small"
                            | "medium"
                            | "large"
                            | "orig"
                            | "4096x4096"
                    )
            }))
    {
        return None;
    }
    let allowed = match host {
        "raw.githubusercontent.com" => [
            "/tigerowo/awesome-gpt-image-2-prompts/main/",
            "/ZeroLu/awesome-gpt-image/main/",
            "/davidwuw0811-boop/awesome-gpt-image2-prompts/main/",
        ]
        .iter()
        .any(|prefix| path.starts_with(prefix)),
        "github.com" => path
            .strip_prefix("/user-attachments/assets/")
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        "pbs.twimg.com" => path.starts_with("/media/") || path.starts_with("/amplify_video_thumb/"),
        "cms-assets.youmind.com" => path.starts_with("/media/"),
        "cdn.imgedify.com" => path.starts_with("/imgedify/") || path.starts_with("/media/"),
        "upload.maynor1024.live" => path.starts_with("/file/"),
        _ => false,
    };
    allowed.then_some(url)
}

fn generated_image_url(raw: &str, service: &str) -> Option<Url> {
    let url = https_media_url(raw)?;
    let origin = Url::parse(service).ok()?.origin();
    let host = url.host_str()?;
    (url.origin() == origin
        || host.ends_with(".r2.cloudflarestorage.com")
        || host.ends_with(".r2.dev")
        || host.ends_with(".blob.core.windows.net"))
    .then_some(url)
}

pub(super) fn reference_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR" {
        Some("image/png")
    } else if bytes.len() >= 4 && bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.len() >= 16 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub(crate) fn request_references(
    legacy: Option<String>,
    list: Option<Vec<String>>,
) -> Result<Vec<String>, OrangeError> {
    let list = list.unwrap_or_default();
    match legacy {
        Some(image) if list.is_empty() => Ok(vec![image]),
        Some(_) => Err(OrangeError::ApiRejected),
        None => Ok(list),
    }
}

fn reference_part(
    data_url: &str,
    number: Option<usize>,
    remaining: &mut usize,
) -> Result<multipart::Part, OrangeError> {
    let (header, encoded) = data_url.split_once(',').ok_or(OrangeError::ApiRejected)?;
    let (mime, extension) = match header {
        "data:image/png;base64" => ("image/png", "png"),
        "data:image/jpeg;base64" => ("image/jpeg", "jpg"),
        "data:image/webp;base64" => ("image/webp", "webp"),
        _ => return Err(OrangeError::ApiRejected),
    };
    if encoded.len() > remaining.div_ceil(3) * 4 {
        return Err(OrangeError::ApiRejected);
    }
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| OrangeError::ApiRejected)?;
    if bytes.len() > *remaining || reference_mime(&bytes) != Some(mime) {
        return Err(OrangeError::ApiRejected);
    }
    *remaining -= bytes.len();
    let filename = match number {
        Some(index) => format!("reference-{index}.{extension}"),
        None => format!("reference.{extension}"),
    };
    multipart::Part::bytes(bytes)
        .file_name(filename)
        .mime_str(mime)
        .map_err(|_| OrangeError::ApiRejected)
}

pub(super) fn raster_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        Some("image/gif")
    } else {
        reference_mime(bytes)
    }
}

fn raster_data_url(bytes: &[u8]) -> Result<String, OrangeError> {
    let mime = raster_mime(bytes).ok_or(OrangeError::InvalidResponse)?;
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

fn generated_inline_image(value: &str) -> Result<String, OrangeError> {
    let (mime, encoded) = match value.strip_prefix("data:") {
        Some(data) => {
            let (mime, encoded) = data.split_once(";base64,").ok_or(OrangeError::InvalidResponse)?;
            (Some(mime), encoded)
        }
        None => (None, value),
    };
    if encoded.len() > MAX_IMAGE.div_ceil(3) * 4 {
        return Err(OrangeError::InvalidResponse);
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| OrangeError::InvalidResponse)?;
    let actual_mime = raster_mime(&bytes).ok_or(OrangeError::InvalidResponse)?;
    if bytes.len() > MAX_IMAGE || mime.is_some_and(|declared| declared != actual_mime) {
        return Err(OrangeError::InvalidResponse);
    }
    Ok(format!("data:{actual_mime};base64,{encoded}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use httpmock::prelude::*;
    use serde_json::json;

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jWQAAAABJRU5ErkJggg==";

    #[tokio::test]
    async fn image_models_only_returns_gpt_image_versions_available_to_this_key() {
        let server = MockServer::start_async().await;
        let oversized = format!("gpt-image-2-{}", "a".repeat(512));
        for (key, models, expected) in [
            (
                "image-key",
                vec![
                    "sora-2", "gpt-5", "gpt-image-1.5", "gpt-image-2.5-sunburst",
                    "gpt-image-1-mini", "gpt-image-1.5", oversized.as_str(),
                ],
                vec!["gpt-image-1-mini", "gpt-image-1.5", "gpt-image-2.5-sunburst"],
            ),
            (
                "text-key",
                vec!["gpt-5.5", "grok-image", "gpt-image-other", "gpt-image-2/edits"],
                vec![],
            ),
        ] {
            server
                .mock_async(|when, then| {
                    when.method(GET)
                        .path("/v1/models")
                        .query_param_missing("client_version")
                        .header("authorization", format!("Bearer {key}"));
                    let list = models.iter().map(|id| json!({"id":id})).collect::<Vec<_>>();
                    then.json_body(json!({"object":"list","data":list}));
                })
                .await;
            assert_eq!(
                ImageStudio::for_test(&server.base_url())
                    .models(key)
                    .await
                    .unwrap(),
                expected
            );
        }
        server
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/v1/models")
                    .header("authorization", "Bearer interrupted");
                then.status(503);
            })
            .await;
        assert!(ImageStudio::for_test(&server.base_url())
            .models("interrupted")
            .await
            .is_err());
    }

    async fn allow_fixture_model(server: &MockServer, model: &str) {
        server
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/v1/models")
                    .header("authorization", "Bearer fixture");
                then.json_body(json!({"data": [{"id": model}]}));
            })
            .await;
    }

    #[tokio::test]
    async fn unavailable_image_model_cannot_submit_a_generation_or_edit() {
        let server = MockServer::start_async().await;
        allow_fixture_model(&server, "gpt-image-1").await;
        let post = server
            .mock_async(|when, then| {
                when.method(POST);
                then.status(500);
            })
            .await;
        let client = ImageStudio::for_test(&server.base_url());
        let reference = format!("data:image/png;base64,{PNG}");
        for input in [&[][..], std::slice::from_ref(&reference)] {
            assert!(matches!(
                client
                    .generate("fixture", "test", "gpt-image-2", "auto", "auto", input)
                    .await,
                Err(OrangeError::ModelUnavailable)
            ));
        }
        post.assert_calls_async(0).await;
    }

    #[tokio::test]
    async fn provider_moderation_code_is_preserved_without_forwarding_provider_messages() {
        let server = MockServer::start_async().await;
        let model = "gpt-image-2.5-flare";
        allow_fixture_model(&server, model).await;
        let rejected = server.mock_async(|when, then| {
            when.method(POST).path("/v1/images/generations");
            then.status(400).json_body(json!({
                "error": {"code":"moderation_blocked","type":"api_error","message":"private provider detail"}
            }));
        }).await;
        let studio = ImageStudio::for_test(&server.base_url());
        let result = studio.generate("fixture", "test", model, "1024x1024", "auto", &[]).await;
        assert!(matches!(result, Err(OrangeError::ImageModerated)));
        rejected.assert_calls_async(1).await;
    }

    #[tokio::test]
    async fn accepts_gateway_inline_url_results_and_rejects_mismatched_media() {
        let server = MockServer::start_async().await;
        let model = "gpt-image-2.5-flare";
        allow_fixture_model(&server, model).await;
        let inline = format!("data:image/png;base64,{PNG}");
        let accepted = server.mock_async(|when, then| {
            when.method(POST).path("/v1/images/generations");
            then.json_body(json!({"data":[{"url":inline}]}));
        }).await;
        let studio = ImageStudio::for_test(&server.base_url());
        assert_eq!(studio.generate("fixture", "test", model, "1024x1024", "auto", &[]).await.unwrap().data_url, inline);
        accepted.assert_calls_async(1).await;
        assert!(generated_inline_image(&format!("data:image/webp;base64,{PNG}")).is_err());
        assert!(generated_inline_image("data:text/html;base64,PHN2Zz4=").is_err());
    }

    #[tokio::test]
    async fn generation_posts_one_image_and_returns_only_raster_data() {
        let server = MockServer::start_async().await;
        allow_fixture_model(&server, "gpt-image-1.5").await;
        let mock = server.mock_async(|when, then| {
            when.method(POST).path("/v1/images/generations")
                .header("authorization", "Bearer fixture")
                .json_body(json!({"model":"gpt-image-1.5","prompt":"mountains","size":"1024x1024","quality":"high","n":1}));
            then.json_body(json!({"data":[{"b64_json": PNG,"url":"https://elsewhere.invalid/?token=secret"}]}));
        }).await;
        let client = ImageStudio::for_test(&server.base_url());
        let result = client
            .generate(
                "fixture",
                "mountains",
                "gpt-image-1.5",
                "1024x1024",
                "high",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({"dataUrl":format!("data:image/png;base64,{PNG}")})
        );
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn editing_posts_the_reference_bytes_and_parameters_to_the_selected_keys_gateway() {
        let server = MockServer::start_async().await;
        allow_fixture_model(&server, "gpt-image-2").await;
        let expected_bytes = STANDARD.decode(PNG).unwrap();
        let mock = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path("/v1/images/edits")
                    .header("authorization", "Bearer fixture")
                    .header_prefix("content-type", "multipart/form-data; boundary=")
                    .body_includes(
                        "name=\"image\"; filename=\"reference.png\"\r\nContent-Type: image/png",
                    )
                    .body_includes("name=\"model\"\r\n\r\ngpt-image-2\r\n")
                    .body_includes(format!("name=\"prompt\"\r\n\r\n{REFERENCE_EDIT_CONTEXT}change background\r\n"))
                    .body_includes("name=\"size\"\r\n\r\n1536x1024\r\n")
                    .body_includes("name=\"quality\"\r\n\r\nmedium\r\n")
                    .body_includes("name=\"n\"\r\n\r\n1\r\n")
                    .body_excludes("name=\"response_format\"")
                    .is_true(move |req| req.body().contains_slice(&expected_bytes));
                then.json_body(json!({"data": [{"b64_json": PNG}]}));
            })
            .await;
        let reference = format!("data:image/png;base64,{PNG}");
        let result = ImageStudio::for_test(&server.base_url())
            .generate(
                "fixture",
                " change background ",
                "gpt-image-2",
                "1536x1024",
                "medium",
                std::slice::from_ref(&reference),
            )
            .await
            .unwrap();
        assert_eq!(result.data_url, reference);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn edits_send_distinct_image_parts_in_reference_order() {
        let server = MockServer::start_async().await;
        allow_fixture_model(&server, "gpt-image-2").await;
        let png = STANDARD.decode(PNG).unwrap();
        let jpeg = vec![0xff, 0xd8, 0xff, 0xab, 0xff, 0xd9];
        let inputs = vec![
            format!("data:image/png;base64,{PNG}"),
            format!("data:image/jpeg;base64,{}", STANDARD.encode(&jpeg)),
        ];
        let mock = server.mock_async(|when, then| {
            when.method(POST).path("/v1/images/edits")
                .header_prefix("content-type", "multipart/form-data; boundary=")
                .body_includes(format!("name=\"prompt\"\r\n\r\n{REFERENCE_EDIT_CONTEXT}use Image 2 with Image 1\r\n"))
                .is_true(move |req| {
                    let bytes = req.body().to_bytes();
                    let image_field = b"name=\"image[]\"";
                    if bytes.windows(image_field.len()).filter(|w| *w == image_field).count() != 2 {
                        return false;
                    }
                    let mut remaining = &bytes[..];
                    for (filename, mime, raw) in [
                        ("reference-1.png", "image/png", &png),
                        ("reference-2.jpg", "image/jpeg", &jpeg),
                    ] {
                        let mut part = format!("name=\"image[]\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
                        part.extend(raw);
                        part.extend(b"\r\n--");
                        let Some(offset) = remaining.windows(part.len()).position(|w| w == part) else {
                            return false;
                        };
                        remaining = &remaining[offset + part.len()..];
                    }
                    true
                });
            then.json_body(json!({"data": [{"b64_json": PNG}]}));
        }).await;
        ImageStudio::for_test(&server.base_url())
            .generate("fixture", "use Image 2 with Image 1", "gpt-image-2", "auto", "auto", &inputs)
            .await.unwrap();
        mock.assert_async().await;
    }

    #[test]
    fn edit_context_respects_the_gateway_limit_without_truncating_user_text() {
        let fits = "图".repeat(MAX_PROMPT_CHARS - REFERENCE_EDIT_CONTEXT.chars().count());
        assert_eq!(reference_edit_prompt(&fits), format!("{REFERENCE_EDIT_CONTEXT}{fits}"));
        let full = "图".repeat(MAX_PROMPT_CHARS);
        assert_eq!(reference_edit_prompt(&full), full);
    }

    #[test]
    fn reference_budget_and_legacy_inputs_are_checked() {
        let reference = format!("data:image/png;base64,{PNG}");
        let size = STANDARD.decode(PNG).unwrap().len();
        let mut remaining = 2 * size;
        reference_part(&reference, Some(1), &mut remaining).unwrap();
        assert_eq!(remaining, size);
        reference_part(&reference, Some(2), &mut remaining).unwrap();
        assert_eq!(remaining, 0);
        assert!(reference_part(&reference, Some(3), &mut remaining).is_err());
        let mut short = size - 1;
        assert!(reference_part(&reference, None, &mut short).is_err());
        assert_eq!(request_references(Some(reference.clone()), None).unwrap(), std::slice::from_ref(&reference));
        assert!(request_references(Some(reference.clone()), Some(vec![reference])).is_err());
        assert!(request_references(None, None).unwrap().is_empty());
    }

    #[tokio::test]
    async fn bad_references_never_submit_an_edit_or_fall_back_to_paid_generation() {
        let server = MockServer::start_async().await;
        let any_post = server
            .mock_async(|when, then| {
                when.method(POST);
                then.status(500);
            })
            .await;
        let client = ImageStudio::for_test(&server.base_url());
        let good = format!("data:image/png;base64,{PNG}");
        for inputs in [vec![good.clone(); MAX_REFERENCE_IMAGES + 1], vec![good, String::new()]] {
            assert!(matches!(
                client.generate("fixture", "edit", "gpt-image-2", "auto", "auto", &inputs).await,
                Err(OrangeError::ApiRejected)
            ));
        }
        for reference in [
            "".to_owned(),
            format!("data:image/jpeg;base64,{PNG}"),
            String::from("data:image/png;base64,?"),
            String::from("https://example.invalid/reference.png"),
        ] {
            assert!(matches!(
                client
                    .generate(
                        "fixture",
                        "edit",
                        "gpt-image-2",
                        "auto",
                        "auto",
                        std::slice::from_ref(&reference)
                    )
                    .await,
                Err(OrangeError::ApiRejected)
            ));
        }
        any_post.assert_calls_async(0).await;
    }

    #[tokio::test]
    async fn gallery_uses_public_endpoint_and_skips_unsafe_cover_links() {
        let server = MockServer::start_async().await;
        server.mock_async(|when, then| {
            when.method(GET).path("/api/prompts").query_param("keyword","a b")
                .query_param("category","system").query_param("page","2").query_param("pageSize","12")
                .header_missing("authorization");
            then.json_body(json!({"code":0,"data":{"total":123,"categories":["system"],"items":[
                {"id":"1","title":"one","prompt":"draw","tags":[],"category":"system","coverUrl":"https://unexpected.test/p.png?token=secret"}
            ]}}));
        }).await;
        let client = ImageStudio::for_test(&server.base_url());
        let page = client.prompts("a b", "system", 2, 12).await.unwrap();
        assert_eq!(page.total, 123);
        assert_eq!(page.items[0].prompt, "draw");
        assert!(page.items[0].cover_url.is_none());
        assert!(!serde_json::to_string(&page).unwrap().contains("secret"));
    }

    #[test]
    fn gallery_treats_nullable_go_slices_as_empty_lists() {
        let empty: PromptPage =
            serde_json::from_value(json!({"total":0, "items":null, "categories":[]})).unwrap();
        assert!(empty.items.is_empty());
        let page: PromptPage = serde_json::from_value(json!({"total":1,"categories":[],"items":[
            {"id":"id","title":"title","prompt":"draw","tags":null,"category":"system","coverUrl":null}
        ]})).unwrap();
        assert!(page.items[0].tags.is_empty());
    }

    #[test]
    fn cover_links_match_the_catalog_sources_and_never_expose_signed_queries() {
        let cover = "https://raw.githubusercontent.com/tigerowo/awesome-gpt-image-2-prompts/main/images/example.png";
        assert!(public_cover(cover).is_some());
        assert!(
            public_cover("https://pbs.twimg.com/media/Example?format=jpg&name=large").is_some()
        );
        for url in [
            "https://raw.githubusercontent.com/other/repo/main/cover.png",
            "https://cdn.imgedify.com/media/a.png?token=secret",
            "https://viewer@cdn.imgedify.com/media/a.png",
            "https://cms-assets.youmind.com:8443/media/a.png",
            "http://cms-assets.youmind.com/media/a.png",
            "https://127.0.0.1/media/a.png",
        ] {
            assert!(public_cover(url).is_none(), "{url}");
        }
    }

    #[tokio::test]
    async fn redirects_do_not_replay_paid_requests_or_forward_the_selected_key() {
        let server = MockServer::start_async().await;
        allow_fixture_model(&server, "gpt-image-2").await;
        let destination = MockServer::start_async().await;
        let redirected = destination
            .mock_async(|_when, then| {
                then.status(200);
            })
            .await;
        let source = server
            .mock_async(|when, then| {
                when.path("/v1/images/generations");
                then.status(307).header("Location", destination.base_url());
            })
            .await;
        let client = ImageStudio::for_test(&server.base_url());
        assert!(client
            .generate("fixture", "mountains", "gpt-image-2", "auto", "auto", &[])
            .await
            .is_err());
        source.assert_async().await;
        redirected.assert_calls_async(0).await;
    }

    #[test]
    fn examples_cannot_inject_active_web_content() {
        assert!(raster_data_url(b"<svg onload='alert(0)'/>").is_err());
        assert!(raster_data_url(b"<!doctype html><img src='https://unknown.test'>").is_err());
    }

    #[test]
    fn generated_urls_use_the_current_brand_origin_or_an_allowed_media_host() {
        let tomato = "https://tomato.beinai.cc";
        let orange = "https://token.cylonai.cn";
        for (service, other_brand) in [(tomato, orange), (orange, tomato)] {
            assert!(generated_image_url(&format!("{service}/media/123.png"), service).is_some());
            assert!(
                generated_image_url(&format!("{other_brand}/media/123.png"), service).is_none()
            );
            assert!(
                generated_image_url("https://bucket.r2.dev/signed.png?signature=x", service)
                    .is_some()
            );
        }
        for raw in [
            "http://tomato.beinai.cc/file",
            "https://tomato.beinai.cc:8443/file",
            "https://tomato.beinai.cc.example.invalid/file",
            "https://user@tomato.beinai.cc/file",
        ] {
            assert!(generated_image_url(raw, tomato).is_none());
        }
    }

    #[test]
    fn generated_parameters_are_bounded_and_model_specific() {
        for (prompt, model, size, quality) in [
            (" ", "gpt-image-2", "auto", "auto"),
            ("ok", "gpt-4", "auto", "auto"),
            ("ok", "sora-2", "auto", "auto"),
            ("ok", "gpt-image-2/../video", "auto", "auto"),
            ("ok", "gpt-image-2", "10000x10000", "high"),
            ("ok", "gpt-image-2", "auto", "unknown"),
        ] {
            assert!(validate_generation(prompt, model, size, quality).is_err());
        }
    }
}
