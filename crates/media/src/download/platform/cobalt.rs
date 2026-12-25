use crate::download::{DownloadError, DownloadResult, Result, platform::send_ok};
use futures::{StreamExt, TryStreamExt, stream};
use guenther_core::config::CobaltConfig;
use reqwest::{
    Client, RequestBuilder,
    header::{ACCEPT, AUTHORIZATION, HeaderValue},
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::{TempDir, tempdir};
use tokio::{
    fs::File,
    io::{AsyncWriteExt, BufWriter},
};
use tracing::{debug, warn};

const FILE_WRITE_BUFFER_BYTES: usize = 64 * 1024;

const REQUEST_TIMEOUT: Duration = Duration::from_mins(5);
/// Keeps `/status` responsive when Cobalt hangs.
const INSTANCE_INFO_TIMEOUT: Duration = Duration::from_secs(5);
/// Caps parallel requests to Cobalt and the source site for large carousels.
const PICKER_CONCURRENCY: usize = 4;
const COBALT_ERR: &str = "Cobalt request failed";

#[derive(Debug, Clone)]
pub(super) struct CobaltClient {
    http: Client,
    api_url: String,
    auth_header: Option<HeaderValue>,
}

impl CobaltClient {
    pub(super) fn new(config: CobaltConfig) -> Result<Self> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(DownloadError::BuildHttpClient)?;
        let auth_header = config.api_key.as_deref().and_then(|key| {
            HeaderValue::from_str(&format!("Api-Key {key}"))
                .inspect_err(|_| {
                    warn!("Ignoring COBALT_API_KEY, which is not a valid header value");
                })
                .ok()
        });
        Ok(Self {
            http,
            api_url: config.api_url,
            auth_header,
        })
    }

    pub(super) async fn download(&self, source_url: &str) -> Result<DownloadResult> {
        let response = self.request_download(source_url).await?;
        let tempdir = tempdir()?;

        let files = match response {
            CobaltResponse::Tunnel { url, filename }
            | CobaltResponse::Redirect { url, filename } => {
                debug!("Cobalt resolved a single file");
                vec![self.download_media(&tempdir, &url, &filename, 0).await?]
            }
            CobaltResponse::Picker { picker } => {
                debug!(items = picker.len(), "Cobalt resolved a picker");
                self.download_picker(&tempdir, picker).await?
            }
            CobaltResponse::LocalProcessing => return Err(DownloadError::CobaltLocalProcessing),
            CobaltResponse::Rejected { error } => {
                return Err(DownloadError::CobaltRejected(error.code));
            }
        };

        if files.is_empty() {
            return Err(DownloadError::NoMediaFound);
        }

        Ok(DownloadResult {
            tempdir,
            files,
            source_text: None,
        })
    }

    /// Return the instance version from the info `GET` on the API root.
    pub(super) async fn instance_version(&self) -> Result<String> {
        let request = self.authorize(
            self.http
                .get(&self.api_url)
                .header(ACCEPT, "application/json")
                .timeout(INSTANCE_INFO_TIMEOUT),
        );
        let info = send_ok(request, COBALT_ERR)
            .await?
            .json::<InstanceInfo>()
            .await
            .map_err(|source| DownloadError::http(COBALT_ERR, source))?;
        Ok(info.cobalt.version)
    }

    async fn request_download(&self, source_url: &str) -> Result<CobaltResponse> {
        let request = self.authorize(
            self.http
                .post(&self.api_url)
                .header(ACCEPT, "application/json")
                .json(&CobaltRequest::new(source_url)),
        );

        debug!("Requesting Cobalt download");
        let response = request
            .send()
            .await
            .map_err(|source| DownloadError::http(COBALT_ERR, source))?;
        debug!(status = %response.status(), "Received Cobalt response");
        response
            .json()
            .await
            .map_err(|source| DownloadError::http(COBALT_ERR, source))
    }

    /// Downloads picker items concurrently, returning paths in picker order.
    async fn download_picker(
        &self,
        tempdir: &TempDir,
        picker: Vec<PickerItem>,
    ) -> Result<Vec<PathBuf>> {
        stream::iter(picker.into_iter().enumerate())
            .map(|(index, item)| async move {
                let filename = format!("media-{index}.{}", extension_for(&item.media_type));
                self.download_media(tempdir, &item.url, &filename, index)
                    .await
            })
            .buffered(PICKER_CONCURRENCY)
            .try_collect()
            .await
    }

    async fn download_media(
        &self,
        tempdir: &TempDir,
        media_url: &str,
        suggested_filename: &str,
        index: usize,
    ) -> Result<PathBuf> {
        let path = tempdir
            .path()
            .join(safe_filename(suggested_filename, index));
        let mut stream = send_ok(self.http.get(media_url), COBALT_ERR)
            .await?
            .bytes_stream();
        let file = File::create(&path).await?;
        let mut writer = BufWriter::with_capacity(FILE_WRITE_BUFFER_BYTES, file);

        let mut bytes = 0_usize;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|source| DownloadError::http(COBALT_ERR, source))?;
            bytes = bytes.saturating_add(chunk.len());
            writer.write_all(&chunk).await?;
        }
        writer.flush().await?;
        debug!(index, bytes, "Downloaded Cobalt media item");

        Ok(path)
    }

    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.auth_header {
            Some(header) => request.header(AUTHORIZATION, header.clone()),
            None => request,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CobaltRequest<'a> {
    url: &'a str,
    video_quality: &'static str,
    youtube_video_codec: &'static str,
    youtube_video_container: &'static str,
    convert_gif: bool,
    filename_style: &'static str,
    always_proxy: bool,
    local_processing: &'static str,
}

impl<'a> CobaltRequest<'a> {
    const fn new(url: &'a str) -> Self {
        Self {
            url,
            video_quality: "1080",
            youtube_video_codec: "h264",
            youtube_video_container: "mp4",
            convert_gif: false,
            filename_style: "basic",
            always_proxy: true,
            local_processing: "disabled",
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "status")]
enum CobaltResponse {
    #[serde(rename = "tunnel")]
    Tunnel { url: String, filename: String },
    #[serde(rename = "redirect")]
    Redirect { url: String, filename: String },
    #[serde(rename = "picker")]
    Picker { picker: Vec<PickerItem> },
    #[serde(rename = "local-processing")]
    LocalProcessing,
    #[serde(rename = "error")]
    Rejected { error: CobaltApiError },
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct PickerItem {
    #[serde(rename = "type")]
    media_type: String,
    url: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct CobaltApiError {
    code: String,
}

#[derive(Debug, Deserialize)]
struct InstanceInfo {
    cobalt: InstanceDetails,
}

#[derive(Debug, Deserialize)]
struct InstanceDetails {
    version: String,
}

pub(super) fn safe_filename(suggested: &str, index: usize) -> String {
    let basename = Path::new(suggested)
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty() && *value != "." && *value != "..")
        .unwrap_or("media");
    format!("{index:03}-{basename}")
}

fn extension_for(media_type: &str) -> &'static str {
    match media_type {
        "photo" => "jpg",
        "video" => "mp4",
        "gif" => "gif",
        _ => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_ok, assert_ok_eq, assert_some};
    use rstest::rstest;
    use serde_json::{from_str, json, to_value};
    use std::fs;
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        net::{TcpListener, TcpStream},
        time::sleep,
    };

    async fn read_request_lines(reader: &mut BufReader<TcpStream>) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            let read = assert_ok!(reader.read_line(&mut line).await);
            if read == 0 || line == "\r\n" {
                break;
            }
            lines.push(line.trim_end().to_owned());
        }
        lines
    }

    async fn write_http_ok(socket: &mut TcpStream, content_type: &str, body: &str) {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        assert_ok!(socket.write_all(response.as_bytes()).await);
    }

    #[tokio::test]
    async fn reads_instance_version_with_api_key() {
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let address = assert_ok!(listener.local_addr());
        let server = tokio::spawn(async move {
            let (socket, _) = assert_ok!(listener.accept().await);
            let mut reader = BufReader::new(socket);
            let headers: Vec<String> = read_request_lines(&mut reader)
                .await
                .into_iter()
                .map(|line| line.to_ascii_lowercase())
                .collect();
            write_http_ok(
                reader.get_mut(),
                "application/json",
                r#"{"cobalt":{"version":"11.0.2","url":"http://cobalt/"},"git":{"commit":"abc"}}"#,
            )
            .await;
            headers
        });
        let client = assert_ok!(CobaltClient::new(CobaltConfig {
            api_url: format!("http://{address}/"),
            api_key: Some("secret".into()),
        }));

        assert_ok_eq!(client.instance_version().await, "11.0.2");

        let headers = assert_ok!(server.await);
        assert_some!(headers.first().filter(|line| line.starts_with("get / ")));
        assert!(
            headers
                .iter()
                .any(|line| line == "authorization: api-key secret")
        );
    }

    #[test]
    fn serializes_cobalt_request_with_api_field_names() {
        let url = "https://www.youtube.com/shorts/example";
        assert_ok_eq!(
            to_value(CobaltRequest::new(url)),
            json!({
                "url": url,
                "videoQuality": "1080",
                "youtubeVideoCodec": "h264",
                "youtubeVideoContainer": "mp4",
                "convertGif": false,
                "filenameStyle": "basic",
                "alwaysProxy": true,
                "localProcessing": "disabled",
            })
        );
    }

    #[rstest]
    #[case::picker(
        r#"{"status":"picker","picker":[{"type":"photo","url":"https://example.com/a"}]}"#,
        CobaltResponse::Picker {
            picker: vec![PickerItem {
                media_type: "photo".into(),
                url: "https://example.com/a".into(),
            }],
        },
    )]
    #[case::error(
        r#"{"status":"error","error":{"code":"error.api.youtube.login"}}"#,
        CobaltResponse::Rejected {
            error: CobaltApiError {
                code: "error.api.youtube.login".into(),
            },
        },
    )]
    fn deserializes_response(#[case] raw: &str, #[case] expected: CobaltResponse) {
        assert_ok_eq!(from_str::<CobaltResponse>(raw), expected);
    }

    #[test]
    fn strips_directories_from_suggested_filename() {
        assert_eq!(safe_filename("../../video.mp4", 2), "002-video.mp4");
        assert_eq!(safe_filename("..", 0), "000-media");
    }

    #[tokio::test]
    async fn downloads_picker_items_in_picker_order() {
        let listener = assert_ok!(TcpListener::bind("127.0.0.1:0").await);
        let address = assert_ok!(listener.local_addr());
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(socket);
                    let lines = read_request_lines(&mut reader).await;
                    let (path, _) = assert_some!(
                        lines
                            .first()
                            .and_then(|line| line.strip_prefix("GET "))
                            .and_then(|rest| rest.split_once(' '))
                    );
                    if path == "/slow" {
                        sleep(Duration::from_millis(200)).await;
                    }
                    write_http_ok(reader.get_mut(), "text/plain", path).await;
                });
            }
        });

        let client = assert_ok!(CobaltClient::new(CobaltConfig::default()));
        let tempdir = assert_ok!(tempdir());
        let bodies = ["/slow", "/fast"];
        let picker = bodies
            .map(|path| PickerItem {
                media_type: "photo".into(),
                url: format!("http://{address}{path}"),
            })
            .into();

        let files = assert_ok!(client.download_picker(&tempdir, picker).await);
        assert_eq!(
            files,
            ["000-media-0.jpg", "001-media-1.jpg"].map(|name| tempdir.path().join(name))
        );
        for (file, body) in files.iter().zip(bodies) {
            assert_ok_eq!(fs::read_to_string(file), body);
        }
    }
}
