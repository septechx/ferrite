use crate::config::structs::ModIdentifier;
use reqwest::{Client, StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::HashMap;

pub const HANGAR_API_URL: &str = "https://hangar.papermc.io/api/v1";
pub const VELOCITY_PLATFORM: &str = "VELOCITY";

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
