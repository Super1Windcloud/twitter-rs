use std::{
    collections::{HashMap, VecDeque},
    io::{Cursor, Read as _},
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
    time::Duration,
};

use image::{ImageReader, Limits, Pixel as _, Rgb, RgbImage};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
};
use reqwest::{Url, blocking::Client};
use serde_json::Value;

use crate::client::http_client;

use super::video::{Playback, source_url};

const MAX_COLUMNS: u16 = 64;
const MAX_ROWS: u16 = 18;
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PREVIEWS: usize = 96;

/// Controls which media previews the timeline displays.
#[derive(Clone, Copy, Debug)]
pub(super) struct MediaVisibility {
    pub images: bool,
    pub videos: bool,
}

impl Default for MediaVisibility {
    fn default() -> Self {
        Self {
            images: true,
            videos: true,
        }
    }
}

pub(super) struct ImageRows {
    pub poster: Option<String>,
    pub video: Option<String>,
    pub post: usize,
    pub row: u16,
    pub area: Rect,
    pub height: u16,
}

#[derive(Clone, Copy)]
pub(super) struct Preview<'a> {
    pub poster: Option<&'a str>,
    pub video: Option<&'a str>,
    pub dimensions: Option<(u32, u32)>,
}

enum Thumbnail {
    Loading,
    Ready(RgbImage),
    Unavailable,
}

pub(super) struct Images {
    requests: SyncSender<(String, Url)>,
    updates: Receiver<(String, Option<RgbImage>)>,
    cache: HashMap<String, Thumbnail>,
    completed: VecDeque<String>,
    color: bool,
}

impl Images {
    pub(super) fn start() -> Self {
        let (requests, incoming) = mpsc::sync_channel::<(String, Url)>(8);
        let (done, updates) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("tweetctl-image-loader".into())
            .spawn(move || {
                let client = http_client().ok();
                while let Ok((key, url)) = incoming.recv() {
                    let thumbnail = client.as_ref().and_then(|client| download(client, url));
                    if done.send((key, thumbnail)).is_err() {
                        break;
                    }
                }
            });
        Self {
            requests,
            updates,
            cache: HashMap::new(),
            completed: VecDeque::new(),
            color: std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        for (key, image) in self.updates.try_iter() {
            self.completed.push_back(key.clone());
            self.cache
                .insert(key, image.map_or(Thumbnail::Unavailable, Thumbnail::Ready));
            changed = true;
        }
        while self.completed.len() > MAX_PREVIEWS {
            if let Some(oldest) = self.completed.pop_front() {
                self.cache.remove(&oldest);
            }
        }
        changed
    }

    pub(super) fn paint(
        &mut self,
        buffer: &mut Buffer,
        visible: &[ImageRows],
        playback: Option<&Playback>,
    ) {
        for preview in visible.iter().filter(|preview| !preview.area.is_empty()) {
            if let Some(frame) =
                playback.and_then(|video| video.frame(preview.post, preview.video.as_deref()))
            {
                paint_image(buffer, preview, frame, self.color);
                continue;
            }
            let Some(poster) = preview.poster.as_deref() else {
                if preview.row == 0 {
                    placeholder(buffer, preview.area, "Video preview · v Play");
                }
                continue;
            };
            if !self.cache.contains_key(poster)
                && let Some(url) = media_url(poster)
            {
                match self.requests.try_send((poster.to_owned(), url)) {
                    Ok(()) => {
                        self.cache.insert(poster.to_owned(), Thumbnail::Loading);
                    }
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => {
                        if preview.row == 0 {
                            placeholder(buffer, preview.area, "Image unavailable");
                        }
                        continue;
                    }
                }
            }
            match self.cache.get(poster) {
                Some(Thumbnail::Ready(image)) => paint_image(buffer, preview, image, self.color),
                Some(Thumbnail::Unavailable) if preview.row == 0 => {
                    placeholder(buffer, preview.area, "Image unavailable");
                }
                None | Some(Thumbnail::Loading) if preview.row == 0 => {
                    placeholder(buffer, preview.area, "Loading image…");
                }
                _ => {}
            }
        }
    }
}

pub(super) fn columns(width: u16) -> u16 {
    width.min(MAX_COLUMNS)
}

pub(super) fn preview_rows(columns: u16, dimensions: Option<(u32, u32)>) -> u16 {
    let columns = u64::from(columns);
    let rows = dimensions.map_or(columns.div_ceil(2), |(width, height)| {
        (columns * u64::from(height)).div_ceil(2 * u64::from(width))
    });
    rows.min(u64::from(MAX_ROWS)) as u16
}

pub(super) fn previews(
    post: &Value,
    visibility: MediaVisibility,
) -> impl Iterator<Item = Preview<'_>> {
    post["media"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(move |item| {
            let (poster, video) = match item["type"].as_str()? {
                "photo" if visibility.images => (item["url"].as_str(), None),
                "video" | "animated_gif" if visibility.videos => (
                    item["posterUrl"].as_str(),
                    item["url"].as_str().filter(|url| source_url(url).is_some()),
                ),
                _ => return None,
            };
            let poster = poster.filter(|url| visibility.images && media_url(url).is_some());
            if poster.is_none() && video.is_none() {
                return None;
            }
            let dimensions = item["width"]
                .as_u64()
                .zip(item["height"].as_u64())
                .and_then(|(width, height)| {
                    Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
                })
                .filter(|&(width, height)| width > 0 && height > 0);
            Some(Preview {
                poster,
                video,
                dimensions,
            })
        })
        .take(4)
}

fn media_url(raw: &str) -> Option<Url> {
    let mut url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("pbs.twimg.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    match url.path_segments()?.next()? {
        "media" => {
            let format = url.query_pairs().find(|(key, value)| {
                key == "format" && matches!(value.as_ref(), "jpg" | "png" | "webp")
            });
            let format = format.map(|(_, value)| value.into_owned());
            url.set_query(None);
            let mut query = url.query_pairs_mut();
            if let Some(format) = format {
                query.append_pair("format", &format);
            }
            query.append_pair("name", "small");
        }
        "ext_tw_video_thumb" | "tweet_video_thumb" | "amplify_video_thumb" => url.set_query(None),
        _ => return None,
    }
    url.set_fragment(None);
    Some(url)
}

fn download(client: &Client, url: Url) -> Option<RgbImage> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(6))
        .send()
        .ok()?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > MAX_BYTES)
    {
        return None;
    }
    let mut bytes = Vec::new();
    response.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    decode(&bytes)
}

fn decode(bytes: &[u8]) -> Option<RgbImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if image.width() == 0 || image.height() == 0 {
        return None;
    }
    Some(
        image
            .thumbnail(u32::from(MAX_COLUMNS), u32::from(MAX_ROWS) * 2)
            .into_rgb8(),
    )
}

fn placeholder(buffer: &mut Buffer, area: Rect, text: &str) {
    buffer.set_stringn(
        area.x,
        area.y,
        text,
        usize::from(area.width),
        Style::new().fg(Color::DarkGray),
    );
}

fn paint_image(buffer: &mut Buffer, preview: &ImageRows, image: &RgbImage, use_color: bool) {
    let (source_width, source_height) = image.dimensions();
    let max_width = u32::from(preview.area.width).min(source_width);
    let max_height = 2 * u32::from(preview.height);
    let width = max_width.min((max_height * source_width / source_height).max(1));
    let height = (width * source_height / source_width).clamp(1, max_height);
    let color = |Rgb([r, g, b]): &Rgb<u8>| Color::Rgb(*r, *g, *b);
    for offset in 0..preview.area.height {
        let upper = 2 * u32::from(preview.row + offset);
        if upper >= height {
            break;
        }
        let lower = (upper + 1).min(height - 1);
        for column in 0..width {
            let x = column * source_width / width;
            if let Some(cell) =
                buffer.cell_mut((preview.area.x + column as u16, preview.area.y + offset))
            {
                let top = image.get_pixel(x, upper * source_height / height);
                let bottom = image.get_pixel(x, lower * source_height / height);
                if use_color {
                    cell.set_char('▀').set_fg(color(top)).set_bg(color(bottom));
                } else {
                    let shades = b" .:-=+*#%@";
                    let level =
                        (usize::from(top.to_luma()[0]) + usize::from(bottom.to_luma()[0])) / 2;
                    cell.set_char(char::from(shades[level * (shades.len() - 1) / 255]));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use image::ImageFormat;

    use super::{
        Buffer, Client, Color, Cursor, ImageRows, Rect, Rgb, RgbImage, Url, download, media_url,
        paint_image,
    };

    #[test]
    fn downloads_and_renders_image_pixels_from_a_fixture() {
        let image = RgbImage::from_fn(1, 2, |_, y| {
            if y == 0 {
                Rgb([240, 10, 20])
            } else {
                Rgb([10, 20, 240])
            }
        });
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).unwrap();
        let server = tiny_http::Server::http(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/photo.png", server.server_addr());
        let worker = std::thread::spawn(move || {
            let request = server.recv().unwrap();
            assert_eq!(request.url(), "/photo.png");
            assert!(
                !request
                    .headers()
                    .iter()
                    .any(|header| header.field.equiv("Authorization")
                        || header.field.equiv("Cookie"))
            );
            request
                .respond(tiny_http::Response::from_data(png.into_inner()))
                .unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let thumbnail = download(&client, Url::parse(&url).unwrap()).unwrap();
        worker.join().unwrap();

        let area = Rect::new(2, 3, 1, 1);
        let mut buffer = Buffer::empty(area);
        paint_image(
            &mut buffer,
            &ImageRows {
                poster: Some(url),
                video: None,
                post: 0,
                row: 0,
                area,
                height: 1,
            },
            &thumbnail,
            true,
        );
        let cell = &buffer[(2, 3)];
        assert_eq!(cell.symbol(), "▀");
        assert_eq!(cell.fg, Color::Rgb(240, 10, 20));
        assert_eq!(cell.bg, Color::Rgb(10, 20, 240));
    }

    #[test]
    fn requests_small_images_only_from_the_media_cdn() {
        let url =
            media_url("https://pbs.twimg.com/media/sample?format=jpg&name=orig&unused=1").unwrap();
        assert_eq!(
            url.as_str(),
            "https://pbs.twimg.com/media/sample?format=jpg&name=small"
        );
        assert!(media_url("https://pbs.twimg.com:8443/media/sample").is_none());
        assert!(media_url("http://127.0.0.1/media/sample").is_none());
        assert!(media_url("https://pbs.twimg.com/profile_images/sample").is_none());
    }
}
