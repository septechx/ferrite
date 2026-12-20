use crate::config::structs::ModIdentifier;
use reqwest::{Client, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::HashMap;

pub const HANGAR_API_URL: &str = "https://hangar.papermc.io/api/v1";
pub const VELOCITY_PLATFORM: &str = "VELOCITY";

#[derive(Debug, Clone, Default)]
pub struct DownloadMetadata {
    pub filename: Option<String>,
    pub size: Option<usize>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Reqwest(#[from] reqwest::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error("Hangar API returned {status}: {message}")]
    Api { status: StatusCode, message: String },

    #[error("Project '{0}' does not exist")]
    ProjectNotFound(String),

    #[error("Version '{0}' does not exist")]
    VersionNotFound(String),

    #[error("No {platform} download is available for version '{version}'")]
    MissingDownload { platform: String, version: String },

    #[error("No download URL is available for version '{version}' on {platform}")]
    MissingDownloadUrl { platform: String, version: String },

    #[error("Invalid URL: {0}")]
    InvalidUrl(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Client for the PaperMC Hangar API.
pub struct Hangar {
    client: Client,
    base_url: String,
}

impl Default for Hangar {
    fn default() -> Self {
        Self::new()
    }
}

impl Hangar {
    pub fn new() -> Self {
        let client = Client::builder()
            .user_agent(concat!("libium/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            client,
            base_url: std::env::var("HANGAR_API_URL")
                .unwrap_or_else(|_| String::from(HANGAR_API_URL)),
        }
    }

    fn build_url(&self, segments: &[&str], query: &[(&str, String)]) -> Result<Url> {
        let mut url = Url::parse(self.base_url.trim_end_matches('/'))
            .map_err(|e| Error::InvalidUrl(e.to_string()))?;
        {
            let mut path_segments = url
                .path_segments_mut()
                .map_err(|_| Error::InvalidUrl(self.base_url.clone()))?;
            for segment in segments {
                path_segments.push(segment);
            }
        }
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(key, value)| (*key, value.as_str())));
        }
        Ok(url)
    }

    async fn get_json<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        let response = self.client.get(url).send().await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(Error::Api {
                status,
                message: body.trim().to_string(),
            });
        }
        Ok(serde_json::from_str(&body)?)
    }

    /// Get information about a project by its slug or numeric id.
    pub async fn get_project(&self, slug_or_id: &str) -> Result<Project> {
        let url = self.build_url(&["projects", slug_or_id], &[])?;
        match self.get_json::<Project>(url).await {
            Err(Error::Api { status, .. }) if status == StatusCode::NOT_FOUND => {
                Err(Error::ProjectNotFound(slug_or_id.to_string()))
            }
            result => result,
        }
    }

    /// Resolve a Hangar project ID to its canonical project slug.
    ///
    /// Other identifiers are returned unchanged. If the project cannot be resolved,
    /// the original identifier is returned so the error surfaces when fetching it.
    pub async fn resolve_identifier(&self, identifier: ModIdentifier) -> ModIdentifier {
        if let ModIdentifier::HangarProject(project, None) = &identifier {
            if project.parse::<i64>().is_ok() {
                if let Ok(project) = self.get_project(project).await {
                    return ModIdentifier::HangarProject(project.namespace.slug, None);
                }
            }
        }
        identifier
    }

    /// Get a single version of a project by its name or numeric id.
    pub async fn get_version(&self, slug_or_id: &str, version: &str) -> Result<Version> {
        let url = self.build_url(&["projects", slug_or_id, "versions", version], &[])?;
        match self.get_json::<Version>(url).await {
            Err(Error::Api { status, .. }) if status == StatusCode::NOT_FOUND => {
                Err(Error::VersionNotFound(version.to_string()))
            }
            result => result,
        }
    }

    /// Get a page of versions of a project, optionally filtered by platform.
    pub async fn get_versions_page(
        &self,
        slug_or_id: &str,
        platform: &str,
        offset: usize,
        limit: usize,
    ) -> Result<VersionPage> {
        let query = [
            ("platform", platform.to_string()),
            ("limit", limit.to_string()),
            ("offset", offset.to_string()),
        ];
        let url = self.build_url(&["projects", slug_or_id, "versions"], &query)?;
        match self.get_json::<VersionPage>(url).await {
            Err(Error::Api { status, .. }) if status == StatusCode::NOT_FOUND => {
                Err(Error::ProjectNotFound(slug_or_id.to_string()))
            }
            result => result,
        }
    }

    /// Fetch the filename and size of a download without downloading its body.
    ///
    /// External Hangar downloads do not include a `fileInfo` object, so servers may
    /// provide the filename through the `Content-Disposition` response header instead.
    pub async fn get_download_metadata(&self, url: &Url) -> Result<DownloadMetadata> {
        let response = self
            .client
            .head(url.clone())
            .send()
            .await?
            .error_for_status()?;
        let filename = response
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(content_disposition_filename);
        let size = response
            .content_length()
            .and_then(|size| usize::try_from(size).ok());
        Ok(DownloadMetadata { filename, size })
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                decoded.push(high * 16 + low);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    decoded
}

fn decode_q_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'_' {
            decoded.push(b' ');
            i += 1;
        } else if bytes[i] == b'=' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                decoded.push(high * 16 + low);
                i += 3;
                continue;
            }
            decoded.push(bytes[i]);
            i += 1;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    decoded
}

fn decode_charset(bytes: &[u8], charset: &str) -> String {
    if charset.eq_ignore_ascii_case("iso-8859-1") {
        bytes.iter().map(|&byte| byte as char).collect()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn decode_rfc2047_filename(value: &str) -> Option<String> {
    let inner = value.strip_prefix("=?")?.strip_suffix("?=")?;
    let mut parts = inner.splitn(3, '?');
    let charset = parts.next()?;
    let encoding = parts.next()?;
    let encoded = parts.next()?;
    let bytes = if encoding.eq_ignore_ascii_case("Q") {
        decode_q_bytes(encoded)
    } else if encoding.eq_ignore_ascii_case("B") {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()?
    } else {
        return None;
    };
    Some(decode_charset(&bytes, charset))
}

fn unquote_header_value(value: &str) -> String {
    let Some(quoted) = value.strip_prefix('"') else {
        return value.to_string();
    };
    let mut unquoted = String::new();
    let mut escaped = false;
    for ch in quoted.chars() {
        if escaped {
            unquoted.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            break;
        } else {
            unquoted.push(ch);
        }
    }
    unquoted
}

fn sanitize_filename(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        None
    } else {
        Some(name.to_string())
    }
}

fn decode_extended_filename(value: &str) -> Option<String> {
    let value = unquote_header_value(value);
    let mut parts = value.splitn(3, '\'');
    let charset = parts.next()?;
    let _language = parts.next()?;
    let encoded = parts.next()?;
    let decoded = decode_charset(&percent_decode_bytes(encoded), charset);
    sanitize_filename(&decoded)
}

fn decode_regular_filename(value: &str) -> Option<String> {
    let value = unquote_header_value(value.trim());
    let decoded = decode_rfc2047_filename(&value).unwrap_or(value);
    sanitize_filename(&decoded)
}

fn content_disposition_filename(value: &str) -> Option<String> {
    let mut extended = None;
    let mut fallback = None;
    for part in value.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("filename*") {
            extended = decode_extended_filename(value);
        } else if key.eq_ignore_ascii_case("filename") && fallback.is_none() {
            fallback = decode_regular_filename(value);
        }
    }
    extended.or(fallback)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub namespace: ProjectNamespace,
    #[serde(default)]
    pub supported_platforms: HashMap<String, Vec<String>>,
}

impl Project {
    pub fn supports_platform(&self, platform: &str) -> bool {
        self.supported_platforms
            .get(platform)
            .is_some_and(|versions| !versions.is_empty())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectNamespace {
    pub owner: String,
    pub slug: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionPage {
    pub pagination: Pagination,
    pub result: Vec<Version>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pagination {
    #[serde(default)]
    pub count: i64,
    #[serde(default)]
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub id: i64,
    #[serde(default)]
    pub project_id: i64,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub channel: VersionChannel,
    #[serde(default)]
    pub downloads: HashMap<String, PlatformDownload>,
    #[serde(default)]
    pub platform_dependencies: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub plugin_dependencies: HashMap<String, Vec<PluginDependency>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionChannel {
    pub name: String,
    #[serde(default)]
    pub flags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformDownload {
    #[serde(default)]
    pub file_info: Option<FileInfo>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub download_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub name: String,
    #[serde(default)]
    pub size_bytes: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDependency {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub project_id: Option<i64>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_disposition_filenames() {
        assert_eq!(
            content_disposition_filename("attachment; filename=floodgate-velocity.jar").as_deref(),
            Some("floodgate-velocity.jar")
        );
        assert_eq!(
            content_disposition_filename(r#"attachment; filename="Floodgate Velocity.jar""#)
                .as_deref(),
            Some("Floodgate Velocity.jar")
        );
        assert_eq!(
            content_disposition_filename(
                r#"attachment; filename="=?UTF-8?Q?floodgate-velocity.jar?="; filename*=UTF-8''floodgate-velocity.jar"#
            )
            .as_deref(),
            Some("floodgate-velocity.jar")
        );
        assert_eq!(
            content_disposition_filename("attachment; filename*=UTF-8''floodgate%2Dvelocity.jar")
                .as_deref(),
            Some("floodgate-velocity.jar")
        );
        assert_eq!(
            content_disposition_filename(
                r#"attachment; filename="=?UTF-8?Q?floodgate-velocity.jar?=""#
            )
            .as_deref(),
            Some("floodgate-velocity.jar")
        );
        assert_eq!(
            content_disposition_filename("attachment; filename=../evil.jar"),
            None
        );
        assert_eq!(content_disposition_filename("attachment"), None);
    }
}
