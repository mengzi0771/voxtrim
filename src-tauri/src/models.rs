//! 本地模型管理：清单、路径判定、URL 构造、断点续传下载、SHA256 校验与删除。
//!
//! 对齐 `docs/spec.md` 第 4.4 节：
//! * **清单**：[`MODEL_MANIFEST`] 声明 3 个模型的下载文件、字节数与内置 SHA256；
//! * **断点续传**：`.downloads/<model_id>/<file>.part` 暂存，HTTP Range 续传，
//!   服务端返回 `200` 时截断重下；
//! * **完整性**：逐文件校验字节数与 SHA256（未内置校验值时仅告警跳过）；
//! * **原子落盘**：校验通过后 `rename` 到 `<root>/<model_id>/<file>`。
//!
//! # 铁律
//!
//! * 生产路径严禁 `.unwrap()` / `.expect()` / `panic!()` / `todo!()`；
//! * 下载网络/HTTP 非 2xx 一律收敛为 [`ErrorCode::ModelDownloadFailed`]，
//!   detail 只含主机与状态码，**严禁**写入完整 URL 或任何凭据；
//! * 取消时**保留** `.part` 以便续传。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::domain::ModelState;
use crate::error::{AppError, ErrorCode};

// ---------------------------------------------------------------------------
// 清单声明
// ---------------------------------------------------------------------------

/// 模型主源：决定不带镜像时 `primary_url` 指向哪里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelSource {
    /// GitHub Releases 单文件资产（仅 silero-vad-v5 可用）。
    Github,
    /// HuggingFace 单文件（`<hf_repo>/resolve/main/<url_name>`）。
    HuggingFace,
}

/// 单个模型文件在清单中的声明。
#[derive(Debug, Clone, Copy)]
pub struct ModelFile {
    /// 下载后的文件名（必须与 sherpa-onnx CLI 实际读取的文件名一致）。
    pub name: &'static str,
    /// 清单声明的完整字节数。
    pub bytes: u64,
    /// 内置 SHA256（小写十六进制）。`None` 表示暂未内置校验值。
    pub sha256: Option<&'static str>,
}

/// 单个模型的清单声明。
#[derive(Debug, Clone, Copy)]
pub struct ModelSpec {
    /// 模型标识（目录名与前端 `modelId`）。
    pub id: &'static str,
    /// 面向用户展示的名称。
    pub display_name: &'static str,
    /// 主源类型。
    pub source: ModelSource,
    /// GitHub Releases 标签（仅 `ModelSource::Github` 参与 URL 构造）。
    pub github_tag: &'static str,
    /// HuggingFace 仓库路径（HuggingFace 主源与全部镜像源共用）。
    pub hf_repo: &'static str,
    /// 远端文件名；`None` 表示与 `name` 相同。
    pub url_name: Option<&'static str>,
    /// 该模型包含的全部文件声明。
    pub files: &'static [ModelFile],
}

/// 全部本地模型清单（恰好 3 项，字节数照抄 `docs/spec.md` 第 4.4 节）。
///
/// 三个模型的全部文件均已内置 SHA256 校验值。主源因模型而异：`silero-vad-v5`
/// 走 GitHub Releases 单文件资产，另两个 ASR 模型走 HuggingFace 单文件
/// （`csukuangfj/*` 命名空间；GitHub Releases 仅提供 `.tar.bz2` 打包件，不作为单文件主源）。
pub const MODEL_MANIFEST: &[ModelSpec] = &[
    ModelSpec {
        id: "silero-vad-v5",
        display_name: "Silero VAD v5",
        source: ModelSource::Github,
        github_tag: "asr-models",
        hf_repo: "csukuangfj/vad",
        url_name: Some("silero_vad_v5.onnx"),
        files: &[ModelFile {
            name: "silero_vad.onnx", // 落地名不变（下游硬编码依赖）
            bytes: 2_313_101,
            sha256: Some("6b99cbfd39246b6706f98ec13c7c50c6b299181f2474fa05cbc8046acc274396"),
        }],
    },
    ModelSpec {
        id: "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8",
        display_name: "SenseVoice 中文增强版（推荐）",
        source: ModelSource::HuggingFace,
        github_tag: "asr-models", // 保留字段以维持结构一致，HuggingFace 源下不参与 URL 构造
        hf_repo: "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17",
        url_name: None,
        files: &[
            ModelFile {
                name: "model.int8.onnx",
                bytes: 239_233_841,
                sha256: Some(
                    "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
                ),
            },
            ModelFile {
                name: "tokens.txt",
                bytes: 315_894,
                sha256: Some(
                    "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
                ),
            },
        ],
    },
    ModelSpec {
        id: "sherpa-onnx-whisper-small",
        display_name: "Whisper Small 多语种兜底",
        source: ModelSource::HuggingFace,
        github_tag: "asr-models",
        hf_repo: "csukuangfj/sherpa-onnx-whisper-small",
        url_name: None,
        files: &[
            ModelFile {
                name: "small-encoder.int8.onnx",
                bytes: 112_442_483,
                sha256: Some(
                    "4cbe7b22fa9026b843b60a68640c747de05bafb1a11b57edc0e66c232d9f33a9",
                ),
            },
            ModelFile {
                name: "small-decoder.int8.onnx",
                bytes: 262_226_114,
                sha256: Some(
                    "acad50b5c782696e91b55914cc5ab4f756f1532f76e22aa6fc615f39fb69a8ee",
                ),
            },
            ModelFile {
                name: "small-tokens.txt",
                bytes: 816_730,
                sha256: Some(
                    "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126",
                ),
            },
        ],
    },
];

// ---------------------------------------------------------------------------
// 路径与状态判定（纯逻辑）
// ---------------------------------------------------------------------------

/// 模型正式安装目录：`<root>/<model_id>/`。
#[must_use]
pub fn model_dir(root: &Path, spec: &ModelSpec) -> PathBuf {
    root.join(spec.id)
}

/// 断点续传暂存目录：`<root>/.downloads/<model_id>/`。
#[must_use]
pub fn download_dir(root: &Path, spec: &ModelSpec) -> PathBuf {
    root.join(".downloads").join(spec.id)
}

/// `<download_dir>/<file>.part`。
#[must_use]
pub fn part_path(root: &Path, spec: &ModelSpec, file: &ModelFile) -> PathBuf {
    download_dir(root, spec).join(format!("{}.part", file.name))
}

/// 判定单个模型当前状态。
///
/// 顺序：全部文件存在且字节数吻合 → `Ready`；否则存在任一 `.part` → `Downloading`；
/// 否则 `NotDownloaded`。`ChecksumFailed` 不由此函数返回（仅在下载校验失败时瞬时发射）。
#[must_use]
pub fn detect_state(root: &Path, spec: &ModelSpec) -> (ModelState, Option<u64>) {
    let dir = model_dir(root, spec);
    if !spec.files.is_empty() {
        let mut total: u64 = 0;
        let mut all_present = true;
        for file in spec.files {
            match std::fs::metadata(dir.join(file.name)) {
                Ok(meta) if meta.len() == file.bytes => total += meta.len(),
                _ => {
                    all_present = false;
                    break;
                }
            }
        }
        if all_present {
            return (ModelState::Ready, Some(total));
        }
    }

    if dir_has_part(&download_dir(root, spec)) {
        return (ModelState::Downloading, None);
    }

    (ModelState::NotDownloaded, None)
}

/// 目录下是否存在任一 `.part` 文件。
fn dir_has_part(dir: &Path) -> bool {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    entries.filter_map(Result::ok).any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.ends_with(".part"))
    })
}

// ---------------------------------------------------------------------------
// URL 构造（纯逻辑）
// ---------------------------------------------------------------------------

/// 远端文件名：`spec.url_name` 存在时优先，否则回退到落地文件名 `file.name`。
fn remote_name<'a>(file: &'a ModelFile, spec: &'a ModelSpec) -> &'a str {
    spec.url_name.unwrap_or(file.name)
}

/// 主源 URL（因模型而异）：
/// * [`ModelSource::Github`] → `https://github.com/k2-fsa/sherpa-onnx/releases/download/<tag>/<name>`；
/// * [`ModelSource::HuggingFace`] → `https://huggingface.co/<hf_repo>/resolve/main/<name>`。
#[must_use]
pub fn primary_url(spec: &ModelSpec, file: &ModelFile) -> String {
    let name = remote_name(file, spec);
    match spec.source {
        ModelSource::Github => format!(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/{}/{name}",
            spec.github_tag
        ),
        ModelSource::HuggingFace => {
            format!("https://huggingface.co/{}/resolve/main/{name}", spec.hf_repo)
        }
    }
}

/// 镜像源：`<mirror>/<hf_repo>/resolve/main/<name>`，`mirror` 尾部斜杠归一化。
///
/// 两种 `source` 均支持；`mirror` 为 `None` / 空串 / 纯空白时返回 `None`。
/// `"https://hf-mirror.com"`、`"https://hf-mirror.com/"`、`"https://hf-mirror.com///"`
/// 产出完全相同的 URL。
#[must_use]
pub fn mirror_url(mirror: Option<&str>, spec: &ModelSpec, file: &ModelFile) -> Option<String> {
    let trimmed = mirror?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    Some(format!(
        "{base}/{}/resolve/main/{}",
        spec.hf_repo,
        remote_name(file, spec)
    ))
}

/// 未配置镜像时的内置兜底镜像前缀（仅在主源实测失败后启用）。
pub const DEFAULT_FALLBACK_MIRROR: &str = "https://hf-mirror.com";

/// 按优先级构造单个文件的候选下载地址。
///
/// * 已配置镜像 → `[镜像, 主源]`；
/// * 未配置镜像 → `[主源, 内置兜底镜像]`。
///
/// 结果去重，且至少包含 1 项。
#[must_use]
pub fn candidate_urls(spec: &ModelSpec, file: &ModelFile, mirror: Option<&str>) -> Vec<String> {
    let primary = primary_url(spec, file);
    let custom = mirror_url(mirror, spec, file);
    let fallback = mirror_url(Some(DEFAULT_FALLBACK_MIRROR), spec, file);

    let mut urls: Vec<String> = Vec::with_capacity(2);
    match custom {
        Some(url) => {
            urls.push(url);
            urls.push(primary);
        }
        None => {
            urls.push(primary);
            if let Some(url) = fallback {
                urls.push(url);
            }
        }
    }
    urls.dedup();
    urls
}

/// Range 请求头值：`bytes=<start>-`；`start == 0` 时返回 `None`（整文件 GET，不带 Range）。
#[must_use]
pub fn range_header(start: u64) -> Option<String> {
    if start == 0 {
        None
    } else {
        Some(format!("bytes={start}-"))
    }
}

// ---------------------------------------------------------------------------
// 下载注册表
// ---------------------------------------------------------------------------

/// 模型下载取消注册表：`model_id -> CancellationToken`。
///
/// 由 Tauri `.manage()` 托管为 `Arc<ModelDownloads>`，供 `commands` 查询/取消。
#[derive(Debug, Default)]
pub struct ModelDownloads {
    inner: Mutex<HashMap<String, CancellationToken>>,
}

impl ModelDownloads {
    /// 构造空注册表。
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// 锁定内部映射；中毒时取回内部数据继续使用（不 panic）。
    fn lock(&self) -> MutexGuard<'_, HashMap<String, CancellationToken>> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// 尝试预留一个下载槽位：已存在同名下载返回 `None`，否则插入并返回新 token。
    #[must_use]
    pub fn try_begin(&self, model_id: &str) -> Option<CancellationToken> {
        let mut map = self.lock();
        if map.contains_key(model_id) {
            return None;
        }
        let token = CancellationToken::new();
        map.insert(model_id.to_string(), token.clone());
        Some(token)
    }

    /// 取消同名下载（若存在）；不存在时幂等无操作。条目由后台任务结束后移除。
    pub fn cancel(&self, model_id: &str) {
        if let Some(token) = self.lock().get(model_id) {
            token.cancel();
        }
    }

    /// 移除下载条目（后台任务结束时调用）。
    pub fn remove(&self, model_id: &str) {
        self.lock().remove(model_id);
    }
}

// ---------------------------------------------------------------------------
// 下载与校验
// ---------------------------------------------------------------------------

/// 下载进度回调（节流由调用方负责）。
pub type ProgressFn<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

/// 构造取消错误（保留 `.part`）。
fn cancelled_error() -> AppError {
    AppError::new(ErrorCode::TaskCancelled, "模型下载已取消，已保留断点续传进度")
}

/// 构造 IO 错误。
fn io_error(context: &str, error: &std::io::Error) -> AppError {
    AppError::new(ErrorCode::InternalIoError, format!("{context}：{error}"))
}

/// 构造下载失败错误。
fn download_failed(detail: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::ModelDownloadFailed, detail)
}

/// 从 URL 中提取主机，仅用于脱敏的排障 detail（不含 query / 凭据）。
fn host_of(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(parsed) => parsed.host_str().unwrap_or("<unknown>").to_string(),
        Err(_) => "<unknown>".to_string(),
    }
}

/// 下载单个模型全部文件；`cancel` 触发时保留 `.part` 并返回 [`ErrorCode::TaskCancelled`]。
///
/// # Errors
///
/// 尺寸不符返回 [`ErrorCode::ModelDownloadFailed`]；校验失败返回
/// [`ErrorCode::ModelChecksumMismatch`]；取消返回 [`ErrorCode::TaskCancelled`]；
/// 目录/文件 IO 失败返回 [`ErrorCode::InternalIoError`]。
pub async fn download_model(
    client: &reqwest::Client,
    root: &Path,
    spec: &ModelSpec,
    mirror: Option<&str>,
    cancel: &CancellationToken,
    on_progress: ProgressFn<'_>,
) -> Result<(), AppError> {
    let target_dir = model_dir(root, spec);
    let staging = download_dir(root, spec);
    if let Err(error) = tokio::fs::create_dir_all(&staging).await {
        return Err(io_error("创建模型下载暂存目录失败", &error));
    }

    let total_bytes: u64 = spec.files.iter().map(|file| file.bytes).sum();
    let mut base_downloaded: u64 = 0;

    for file in spec.files {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }

        let part = part_path(root, spec, file);
        let start = match tokio::fs::metadata(&part).await {
            Ok(meta) => meta.len(),
            Err(_) => 0,
        };

        let candidates = candidate_urls(spec, file, mirror);
        let mut picked: Option<(reqwest::Response, u64, String)> = None;
        let mut last_failure = String::new();

        for (index, target_url) in candidates.iter().enumerate() {
            let host = host_of(target_url);
            let mut request = client.get(target_url);
            if let Some(range) = range_header(start) {
                request = request.header(reqwest::header::RANGE, range);
            }

            match request.send().await {
                Ok(response) => {
                    let status = response.status();
                    if status.is_success() {
                        let resume_from = if status == reqwest::StatusCode::PARTIAL_CONTENT {
                            start
                        } else {
                            0
                        };
                        picked = Some((response, resume_from, host));
                        break;
                    }
                    last_failure = format!("主机 {host} 返回状态码 {}", status.as_u16());
                }
                Err(_) => {
                    last_failure = format!("主机 {host} 网络异常");
                }
            }

            tracing::warn!(
                model_id = spec.id,
                file = file.name,
                attempt = index + 1,
                total = candidates.len(),
                detail = %last_failure,
                "模型下载源不可用，尝试下一个源"
            );
        }

        let (mut response, resume_from, host) = match picked {
            Some(parts) => parts,
            None => {
                return Err(download_failed(format!(
                    "模型下载失败：{} 个下载源均不可用（最后一次：{last_failure}）",
                    candidates.len()
                )))
            }
        };

        let opened = if resume_from > 0 {
            tokio::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&part)
                .await
        } else {
            tokio::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&part)
                .await
        };
        let mut writer = match opened {
            Ok(writer) => writer,
            Err(error) => return Err(io_error("打开模型暂存文件失败", &error)),
        };

        let mut written = resume_from;
        loop {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    let _ = writer.flush().await;
                    return Err(cancelled_error());
                }
                result = response.chunk() => match result {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break,
                    Err(error) => {
                        return Err(download_failed(format!(
                            "读取模型响应流失败：主机 {host}：{error}"
                        )))
                    }
                },
            };
            if let Err(error) = writer.write_all(&chunk).await {
                return Err(io_error("写入模型暂存文件失败", &error));
            }
            written += chunk.len() as u64;
            on_progress(base_downloaded.saturating_add(written), total_bytes);
        }
        let _ = writer.flush().await;
        drop(writer);

        // 尺寸与 SHA256 校验（失败时删除 .part）。
        validate_part(&part, spec.id, file).await?;

        // 原子重命名到正式目录。
        if let Err(error) = tokio::fs::create_dir_all(&target_dir).await {
            return Err(io_error("创建模型安装目录失败", &error));
        }
        let destination = target_dir.join(file.name);
        if tokio::fs::metadata(&destination).await.is_ok() {
            if let Err(error) = tokio::fs::remove_file(&destination).await {
                return Err(io_error("删除旧模型文件失败", &error));
            }
        }
        if let Err(error) = tokio::fs::rename(&part, &destination).await {
            return Err(io_error("模型文件原子重命名失败", &error));
        }

        base_downloaded = base_downloaded.saturating_add(file.bytes);
    }

    match tokio::fs::remove_dir(&staging).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(dir = %staging.display(), %error, "删除空的模型暂存目录失败（已忽略）");
        }
    }

    Ok(())
}

/// 校验单个 `.part`：尺寸不符 → [`ErrorCode::ModelDownloadFailed`]；
/// SHA256 不符 → [`ErrorCode::ModelChecksumMismatch`]。失败均删除 `.part`。
async fn validate_part(part: &Path, model_id: &str, file: &ModelFile) -> Result<(), AppError> {
    let actual = match tokio::fs::metadata(part).await {
        Ok(meta) => meta.len(),
        Err(error) => return Err(io_error("读取模型文件元数据失败", &error)),
    };
    if actual != file.bytes {
        let _ = tokio::fs::remove_file(part).await;
        return Err(download_failed(format!(
            "模型文件 {} 大小不符：期望 {} 字节，实际 {} 字节",
            file.name, file.bytes, actual
        )));
    }

    match file.sha256 {
        Some(expected) => {
            let actual_hex = sha256_file(part).await?;
            if !actual_hex.eq_ignore_ascii_case(expected) {
                let _ = tokio::fs::remove_file(part).await;
                return Err(AppError::new(
                    ErrorCode::ModelChecksumMismatch,
                    format!(
                        "模型文件 {} 校验失败：期望 {}，实际 {}",
                        file.name, expected, actual_hex
                    ),
                ));
            }
        }
        None => {
            tracing::warn!(
                model_id,
                file = file.name,
                "该模型文件未内置 SHA256 校验值，本次跳过完整性校验"
            );
        }
    }

    Ok(())
}

/// 流式计算文件 SHA256，返回小写十六进制字符串。
async fn sha256_file(path: &Path) -> Result<String, AppError> {
    use sha2::{Digest, Sha256};

    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) => return Err(io_error("打开待校验文件失败", &error)),
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = match file.read(&mut buffer).await {
            Ok(read) => read,
            Err(error) => return Err(io_error("读取待校验文件失败", &error)),
        };
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    Ok(hex_lower(digest.as_ref()))
}

/// 字节切片转小写十六进制（手写，避免引入 `hex` 依赖）。
fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

// ---------------------------------------------------------------------------
// 删除
// ---------------------------------------------------------------------------

/// 删除模型正式目录与对应 `.downloads` 暂存目录（均不存在时幂等成功）。
///
/// # Errors
///
/// 目录存在但删除失败时返回 [`ErrorCode::InternalIoError`]。
pub async fn delete_model(root: &Path, spec: &ModelSpec) -> Result<(), AppError> {
    remove_dir_all_if_exists(&model_dir(root, spec)).await?;
    remove_dir_all_if_exists(&download_dir(root, spec)).await?;
    Ok(())
}

/// 删除目录，`NotFound` 视为成功。
async fn remove_dir_all_if_exists(dir: &Path) -> Result<(), AppError> {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(
            &format!("删除模型目录失败：{}", dir.display()),
            &error,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_FILE: ModelFile = ModelFile {
        name: "model.onnx",
        bytes: 3,
        sha256: None,
    };

    const TEST_SPEC: ModelSpec = ModelSpec {
        id: "test-model",
        display_name: "Test Model",
        source: ModelSource::Github,
        github_tag: "asr-models",
        hf_repo: "org/repo",
        url_name: None,
        files: &[TEST_FILE],
    };

    fn temp_root() -> PathBuf {
        // 首选系统临时目录；受限沙箱下 TEMP 可能不可写，回退到仓库 `target/tmp`
        //（位于工作区且被 `.gitignore` 忽略，绝不污染仓库根目录）。
        let primary = std::env::temp_dir().join(format!("voxtrim-models-test-{}", uuid::Uuid::new_v4()));
        if std::fs::create_dir_all(&primary).is_ok() {
            return primary;
        }
        let fallback = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("tmp")
            .join(format!("voxtrim-models-test-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&fallback);
        fallback
    }

    #[test]
    fn primary_url_matches_github_release_layout() {
        assert_eq!(
            primary_url(&TEST_SPEC, &TEST_FILE),
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/model.onnx"
        );
    }

    #[test]
    fn primary_url_uses_huggingface_for_hf_source() {
        const HF_SPEC: ModelSpec = ModelSpec {
            id: "test-hf",
            display_name: "Test HF Model",
            source: ModelSource::HuggingFace,
            github_tag: "asr-models",
            hf_repo: "org/repo",
            url_name: None,
            files: &[TEST_FILE],
        };
        assert_eq!(
            primary_url(&HF_SPEC, &TEST_FILE),
            "https://huggingface.co/org/repo/resolve/main/model.onnx"
        );
    }

    #[test]
    fn url_name_overrides_remote_file_name() {
        const RENAMED_SPEC: ModelSpec = ModelSpec {
            id: "test-renamed",
            display_name: "Test Renamed Model",
            source: ModelSource::Github,
            github_tag: "asr-models",
            hf_repo: "org/repo",
            url_name: Some("remote.onnx"),
            files: &[TEST_FILE],
        };
        let url = primary_url(&RENAMED_SPEC, &TEST_FILE);
        assert!(url.ends_with("/remote.onnx"), "URL 应以远端文件名结尾：{url}");
        assert_eq!(TEST_FILE.name, "model.onnx", "落地文件名不得受 url_name 影响");
    }

    #[test]
    fn mirror_url_honors_url_name_for_github_source() {
        const SILERO_SPEC: ModelSpec = ModelSpec {
            id: "silero-vad-v5",
            display_name: "Silero VAD v5",
            source: ModelSource::Github,
            github_tag: "asr-models",
            hf_repo: "csukuangfj/vad",
            url_name: Some("silero_vad_v5.onnx"),
            files: &[ModelFile {
                name: "silero_vad.onnx",
                bytes: 2_313_101,
                sha256: None,
            }],
        };
        assert_eq!(
            mirror_url(Some("https://hf-mirror.com"), &SILERO_SPEC, &SILERO_SPEC.files[0]),
            Some(
                "https://hf-mirror.com/csukuangfj/vad/resolve/main/silero_vad_v5.onnx"
                    .to_string()
            )
        );
    }

    #[test]
    fn manifest_all_files_have_sha256() {
        for spec in MODEL_MANIFEST {
            for file in spec.files {
                let sha = file
                    .sha256
                    .unwrap_or_else(|| panic!("模型 {} 的文件 {} 缺少内置 SHA256", spec.id, file.name));
                assert_eq!(sha.len(), 64, "文件 {} 的 SHA256 长度必须为 64：{sha}", file.name);
                assert!(
                    sha.chars()
                        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
                    "文件 {} 的 SHA256 必须为小写十六进制：{sha}",
                    file.name
                );
            }
        }
    }

    #[test]
    fn mirror_url_normalizes_trailing_slashes() {
        let expected = Some("https://hf-mirror.com/org/repo/resolve/main/model.onnx".to_string());
        assert_eq!(mirror_url(None, &TEST_SPEC, &TEST_FILE), None);
        assert_eq!(mirror_url(Some(""), &TEST_SPEC, &TEST_FILE), None);
        assert_eq!(mirror_url(Some("   "), &TEST_SPEC, &TEST_FILE), None);
        assert_eq!(
            mirror_url(Some("https://hf-mirror.com"), &TEST_SPEC, &TEST_FILE),
            expected
        );
        assert_eq!(
            mirror_url(Some("https://hf-mirror.com/"), &TEST_SPEC, &TEST_FILE),
            expected
        );
        assert_eq!(
            mirror_url(Some("https://hf-mirror.com///"), &TEST_SPEC, &TEST_FILE),
            expected
        );
    }

    #[test]
    fn range_header_none_for_zero_start() {
        assert_eq!(range_header(0), None);
    }

    #[test]
    fn range_header_formats_open_ended_range() {
        assert_eq!(range_header(1), Some("bytes=1-".to_string()));
        assert_eq!(range_header(1024), Some("bytes=1024-".to_string()));
    }

    #[test]
    fn candidate_urls_without_mirror_prefers_primary_then_fallback() {
        let urls = candidate_urls(&TEST_SPEC, &TEST_FILE, None);
        assert_eq!(urls.len(), 2, "未配置镜像时必须恰好有 2 个候选源：{urls:?}");
        assert_eq!(
            urls[0],
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/model.onnx"
        );
        assert_eq!(
            urls[1],
            "https://hf-mirror.com/org/repo/resolve/main/model.onnx"
        );
    }

    #[test]
    fn candidate_urls_with_mirror_prefers_custom_mirror_then_primary() {
        let urls = candidate_urls(&TEST_SPEC, &TEST_FILE, Some("https://mirror.example.com/"));
        assert_eq!(urls.len(), 2, "已配置镜像时必须恰好有 2 个候选源：{urls:?}");
        assert_eq!(
            urls[0],
            "https://mirror.example.com/org/repo/resolve/main/model.onnx"
        );
        assert_eq!(
            urls[1],
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/model.onnx"
        );
        assert!(
            !urls.iter().any(|url| url.contains(DEFAULT_FALLBACK_MIRROR)),
            "已配置镜像时不得再混入内置兜底镜像：{urls:?}"
        );
    }

    #[test]
    fn candidate_urls_carries_url_name_for_both_entries() {
        const SILERO_SPEC: ModelSpec = ModelSpec {
            id: "silero-vad-v5",
            display_name: "Silero VAD v5",
            source: ModelSource::Github,
            github_tag: "asr-models",
            hf_repo: "csukuangfj/vad",
            url_name: Some("silero_vad_v5.onnx"),
            files: &[ModelFile {
                name: "silero_vad.onnx",
                bytes: 2_313_101,
                sha256: None,
            }],
        };
        let urls = candidate_urls(&SILERO_SPEC, &SILERO_SPEC.files[0], None);
        assert_eq!(urls.len(), 2, "未配置镜像时必须恰好有 2 个候选源：{urls:?}");
        for url in &urls {
            assert!(
                url.ends_with("/silero_vad_v5.onnx"),
                "候选源必须使用远端文件名 url_name：{url}"
            );
        }
        assert_ne!(urls[0], urls[1], "主源与兜底镜像不得相同：{urls:?}");
    }

    #[test]
    fn candidate_urls_without_mirror_never_duplicates_entries() {
        for spec in MODEL_MANIFEST {
            let urls = candidate_urls(spec, &spec.files[0], None);
            assert_eq!(
                urls.len(),
                2,
                "模型 {} 未配置镜像时必须恰好有 2 个候选源：{urls:?}",
                spec.id
            );
            assert_ne!(urls[0], urls[1], "模型 {} 的候选源不得重复：{urls:?}", spec.id);
        }
    }

    #[test]
    fn candidate_urls_blank_mirror_falls_back_to_primary_and_default() {
        let from_blank = candidate_urls(&TEST_SPEC, &TEST_FILE, Some("   "));
        let from_none = candidate_urls(&TEST_SPEC, &TEST_FILE, None);
        assert_eq!(from_blank, from_none, "纯空白镜像必须等同未配置镜像");
    }

    #[test]
    fn detect_state_not_downloaded_when_dirs_absent() {
        let root = temp_root();
        std::fs::create_dir_all(&root).expect("应可创建临时根目录");
        let (state, installed) = detect_state(&root, &TEST_SPEC);
        assert_eq!(state, ModelState::NotDownloaded);
        assert_eq!(installed, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detect_state_downloading_when_only_part_exists() {
        let root = temp_root();
        let staging = download_dir(&root, &TEST_SPEC);
        std::fs::create_dir_all(&staging).expect("应可创建暂存目录");
        std::fs::write(staging.join("model.onnx.part"), b"x").expect("应可写入 .part");
        let (state, installed) = detect_state(&root, &TEST_SPEC);
        assert_eq!(state, ModelState::Downloading);
        assert_eq!(installed, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detect_state_ready_when_all_files_match_declared_bytes() {
        let root = temp_root();
        let installed_dir = model_dir(&root, &TEST_SPEC);
        std::fs::create_dir_all(&installed_dir).expect("应可创建安装目录");
        std::fs::write(installed_dir.join(TEST_FILE.name), b"abc").expect("应可写入模型文件");
        let (state, installed) = detect_state(&root, &TEST_SPEC);
        assert_eq!(state, ModelState::Ready);
        assert_eq!(installed, Some(3));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn checksum_mismatch_removes_part_and_reports_code() {
        const BAD_FILE: ModelFile = ModelFile {
            name: "bad.onnx",
            bytes: 4,
            sha256: Some("0000000000000000000000000000000000000000000000000000000000000000"),
        };
        let root = temp_root();
        let staging = download_dir(&root, &TEST_SPEC);
        std::fs::create_dir_all(&staging).expect("应可创建暂存目录");
        let part = staging.join("bad.onnx.part");
        // 字节数正确（4），但内容错误，必然触发 SHA256 不匹配。
        std::fs::write(&part, b"abcd").expect("应可写入 .part");

        let error = validate_part(&part, "test-model", &BAD_FILE)
            .await
            .expect_err("错误内容必须返回校验失败");
        assert_eq!(error.code, ErrorCode::ModelChecksumMismatch);
        assert!(!part.exists(), "校验失败后 .part 必须被删除");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manifest_has_three_models_and_positive_sizes() {
        assert_eq!(MODEL_MANIFEST.len(), 3, "清单必须恰好包含 3 个模型");
        for spec in MODEL_MANIFEST {
            assert!(!spec.files.is_empty(), "模型 {} 的文件列表不得为空", spec.id);
            for file in spec.files {
                assert!(file.bytes > 0, "文件 {} 的字节数必须为正", file.name);
            }
        }
    }
}
