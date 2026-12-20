use super::{
    from_gh_asset, from_gh_releases, from_hangar_version, from_mr_version, try_from_cf_file,
    DistributionDeniedError, DownloadData, Metadata,
};
use crate::{
    config::{
        filters::Filter,
        structs::{Mod, ModIdentifier},
    },
    iter_ext::IterExt as _,
    CURSEFORGE_API, GITHUB_API, HANGAR_API, MODRINTH_API,
};
use std::cmp::Reverse;

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub enum Error {
    DistributionDenied(#[from] DistributionDeniedError),
    CheckError(#[from] super::check::Error),
    #[error("The pin provided is an invalid identifier")]
    InvalidPinID,
    #[error("Modrinth: {0}")]
    ModrinthError(#[from] ferinth::Error),
    #[error("CurseForge: {0}")]
    CurseForgeError(#[from] furse::Error),
    #[error("GitHub: {0:#?}")]
    GitHubError(#[from] octocrab::Error),
    #[error("Hangar: {0}")]
    HangarError(#[from] crate::hangar::Error),
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum FetchLatestHangarError {
    #[error(transparent)]
    Hangar(#[from] crate::hangar::Error),
    #[error(transparent)]
    Check(#[from] super::check::Error),
}

/// Fetches the latest Hangar version for `project` that passes `filters`.
///
/// Hangar versions are not tied to a Minecraft version, so game version filters are ignored.
/// Versions are requested in pages and the first page with a compatible version is used.
pub(crate) async fn fetch_latest_hangar(
    project: &str,
    filters: Vec<Filter>,
) -> std::result::Result<(Metadata, DownloadData), FetchLatestHangarError> {
    let filters = filters
        .into_iter()
        .filter(|filter| {
            !matches!(
                filter,
                Filter::GameVersionStrict(_) | Filter::GameVersionMinor(_)
            )
        })
        .collect_vec();

    const LIMIT: usize = 25;
    let mut offset = 0;
    let mut last_error = super::check::Error::IntersectFailure;
    loop {
        let page = HANGAR_API
            .get_versions_page(project, crate::hangar::VELOCITY_PLATFORM, offset, LIMIT)
            .await?;
        let page_len = page.result.len();
        let mut downloads = Vec::with_capacity(page_len);
        for version in page.result {
            match from_hangar_version(version, crate::hangar::VELOCITY_PLATFORM) {
                Ok(download) => downloads.push(download),
                Err(
                    crate::hangar::Error::MissingDownload { .. }
                    | crate::hangar::Error::MissingDownloadUrl { .. },
                ) => continue,
                Err(err) => return Err(err.into()),
            }
        }

        if !downloads.is_empty() {
            match super::check::select_latest(
                downloads.iter().map(|(metadata, _)| metadata),
                filters.clone(),
            )
            .await
            {
                Ok(index) => {
                    return downloads
                        .into_iter()
                        .nth(index)
                        .ok_or(super::check::Error::IntersectFailure.into());
                }
                Err(
                    err @ (super::check::Error::FilterEmpty(_)
                    | super::check::Error::IntersectFailure),
                ) => {
                    last_error = err;
                }
                Err(err) => return Err(err.into()),
            }
        }

        offset += page_len;
        if page_len == 0 || offset as i64 >= page.pagination.count {
            return Err(last_error.into());
        }
    }
}

async fn resolve_hangar_download(mut download: DownloadData) -> DownloadData {
    // External Hangar downloads have no `fileInfo` (and therefore no size).
    // Ask the download server for the filename via `Content-Disposition`.
    if download.length == 0 {
        if let Ok(metadata) = HANGAR_API
            .get_download_metadata(&download.download_url)
            .await
        {
            if let Some(filename) = metadata.filename {
                download.output = filename.into();
            }
            if let Some(size) = metadata.size {
                download.length = size;
            }
        }
    }

    let filename = download
        .output
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if filename.is_empty() {
        download.output = "plugin.jar".into();
    } else if download.output.extension().is_none() {
        download.output = format!("{filename}.jar").into();
    }
    download
}

impl Mod {
    pub async fn fetch_download_file(&self, profile_filters: Vec<Filter>) -> Result<DownloadData> {
        match &self.identifier {
            ModIdentifier::CurseForgeProject(mod_id, Some(pin)) => {
                Ok(try_from_cf_file(CURSEFORGE_API.get_mod_file(*mod_id, *pin).await?)?.1)
            }
            ModIdentifier::ModrinthProject(_, Some(pin)) => {
                Ok(from_mr_version(MODRINTH_API.version_get(pin).await?).1)
            }
            ModIdentifier::GitHubRepository((owner, repo), Some(pin)) => Ok(from_gh_asset(
                GITHUB_API
                    .repos(owner, repo)
                    .releases()
                    .list()
                    .send()
                    .await?
                    .items
                    .into_iter()
                    .flat_map(|release| release.assets)
                    .find(|asset| &asset.node_id == pin)
                    .ok_or(Error::InvalidPinID)?,
            )),
            ModIdentifier::HangarProject(project, Some(pin)) => {
                let version = HANGAR_API.get_version(project, pin).await?;
                let (_, download) = from_hangar_version(version, crate::hangar::VELOCITY_PLATFORM)?;
                Ok(resolve_hangar_download(download).await)
            }
            ModIdentifier::HangarProject(project, None) => {
                let filters = if self.override_filters {
                    self.filters.clone()
                } else {
                    [profile_filters, self.filters.clone()].concat()
                };
                let (_, download) =
                    fetch_latest_hangar(project, filters)
                        .await
                        .map_err(|err| match err {
                            FetchLatestHangarError::Hangar(err) => Error::HangarError(err),
                            FetchLatestHangarError::Check(err) => Error::CheckError(err),
                        })?;
                Ok(resolve_hangar_download(download).await)
            }
            id => {
                let download_files = match &id {
                    ModIdentifier::CurseForgeProject(id, None) => {
                        let mut files = CURSEFORGE_API.get_mod_files(*id).await?;
                        files.sort_unstable_by_key(|f| Reverse(f.file_date));
                        files
                            .into_iter()
                            .map(|f| try_from_cf_file(f).map_err(Into::into))
                            .collect::<Result<Vec<_>>>()?
                    }
                    ModIdentifier::ModrinthProject(id, None) => MODRINTH_API
                        .version_list(id)
                        .await?
                        .into_iter()
                        .map(from_mr_version)
                        .collect_vec(),
                    ModIdentifier::GitHubRepository((owner, repo), None) => GITHUB_API
                        .repos(owner, repo)
                        .releases()
                        .list()
                        .send()
                        .await
                        .map(|r| from_gh_releases(r.items))?,
                    _ => unreachable!(),
                };

                let index = super::check::select_latest(
                    download_files.iter().map(|(m, _)| m),
                    if self.override_filters {
                        self.filters.clone()
                    } else {
                        [profile_filters.clone(), self.filters.clone().clone()].concat()
                    },
                )
                .await?;
                Ok(download_files.into_iter().nth(index).unwrap().1)
            }
        }
    }
}
