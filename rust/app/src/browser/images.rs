use std::{
    collections::{HashMap, VecDeque},
    io::{Cursor, Read as _},
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
    time::Duration,
};

use image::{DynamicImage, ImageReader, Limits, Pixel as _, Rgb, RgbImage, imageops};
use ratatui::{
    buffer::Buffer,
    layout::{Rect, Size},
    style::{Color, Style},
    widgets::Widget as _,
};
use ratatui_image::{
    Image, Resize,
    picker::{Picker, ProtocolType, cap_parser::QueryStdioOptions},
    sliced::{SlicedImage, SlicedProtocol},
};
use reqwest::{Url, blocking::Client};
use serde_json::Value;

use crate::client::http_client;

use super::video::{Playback, source_url};

const MAX_COLUMNS: u16 = 96;
const MAX_ROWS: u16 = 26;
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PREVIEWS: usize = 96;
const MAX_NATIVE_PREVIEWS: usize = 24;
const CHARACTER_IMAGE_SIZE: (u32, u32) = (MAX_COLUMNS as u32 * 2, MAX_ROWS as u32 * 4);
const NATIVE_IMAGE_SIZE: (u32, u32) = (1024, 768);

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
    pub kind: ImageKind,
    pub poster: Option<String>,
    pub video: Option<String>,
    pub post: usize,
    pub row: u16,
    pub area: Rect,
    pub height: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageKind {
    Media,
    Avatar,
}

impl ImageKind {
    fn url(self, raw: &str) -> Option<Url> {
        match self {
            Self::Media => media_url(raw),
            Self::Avatar => avatar_url(raw),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Preview<'a> {
    pub poster: Option<&'a str>,
    pub video: Option<&'a str>,
    pub dimensions: Option<(u32, u32)>,
}

impl Preview<'_> {
    pub(super) fn columns(self, width: u16) -> u16 {
        width.min(if self.video.is_some() {
            64
        } else {
            MAX_COLUMNS
        })
    }

    pub(super) fn rows(self, width: u16) -> u16 {
        let columns = u64::from(self.columns(width));
        let rows = self
            .dimensions
            .map_or(columns.div_ceil(2), |(width, height)| {
                (columns * u64::from(height)).div_ceil(2 * u64::from(width))
            });
        rows.min(u64::from(if self.video.is_some() { 18 } else { MAX_ROWS })) as u16
    }
}

enum Thumbnail {
    Loading,
    Ready {
        source: RgbImage,
        encoded: Option<(Size, EncodedPreview)>,
    },
    Unavailable,
}

enum EncodedPreview {
    Graphics(Box<SlicedProtocol>),
    Pixels(RgbImage),
}

impl EncodedPreview {
    fn new(picker: &Picker, preview: &ImageRows, source: &RgbImage, mode: PixelMode) -> Self {
        let filter = Some(imageops::FilterType::Lanczos3);
        let resize = match picker.protocol_type() {
            ProtocolType::Halfblocks if matches!(mode, PixelMode::Monochrome) => None,
            ProtocolType::Halfblocks => Some(Resize::Scale(filter)),
            _ => Some(Resize::Fit(filter)),
        };
        if let Some(resize) = resize {
            // Keep the source pixels in the cache so resizing the terminal can re-encode them.
            let image = DynamicImage::ImageRgb8(source.clone());
            let size = Size::new(preview.area.width, preview.height);
            if let Ok(protocol) = SlicedProtocol::new_with_resize(picker, image, size, resize) {
                return Self::Graphics(Box::new(protocol));
            }
        }
        let (width, height) = raster_size(preview, source, mode);
        Self::Pixels(imageops::resize(
            source,
            width,
            height,
            imageops::FilterType::Lanczos3,
        ))
    }

    fn paint(&self, buffer: &mut Buffer, preview: &ImageRows, mode: PixelMode) {
        match self {
            Self::Graphics(protocol) => match protocol.as_ref() {
                // The iTerm2 widget can draw past the bottom when clipping both ends.
                SlicedProtocol::Sliced(rows) => {
                    for (y, slice) in (preview.area.y..preview.area.bottom())
                        .zip(rows.iter().skip(usize::from(preview.row)))
                    {
                        let row = Rect::new(preview.area.x, y, preview.area.width, 1);
                        Image::new(slice).render(row, buffer);
                    }
                }
                protocol => SlicedImage::new(protocol, (0, -(preview.row as i16)).into())
                    .render(preview.area, buffer),
            },
            Self::Pixels(image) => paint_raster(buffer, preview, image, mode),
        }
    }
}

#[derive(Clone, Copy)]
enum PixelMode {
    Color,
    Monochrome,
}

impl PixelMode {
    fn samples(self) -> (u32, u32) {
        match self {
            Self::Color => (1, 2),
            Self::Monochrome => (2, 4),
        }
    }
}

pub(super) struct Images {
    requests: SyncSender<(String, Url)>,
    updates: Receiver<(String, Option<RgbImage>)>,
    cache: HashMap<String, Thumbnail>,
    completed: VecDeque<String>,
    picker: Picker,
    mode: PixelMode,
}

impl Images {
    pub(super) fn start() -> Self {
        let mode = if std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()) {
            PixelMode::Color
        } else {
            PixelMode::Monochrome
        };
        let picker = match mode {
            PixelMode::Color => Picker::from_query_stdio_with_options(QueryStdioOptions {
                timeout_ms: 250,
                ..QueryStdioOptions::default()
            })
            .ok()
            .filter(|picker| {
                let size = picker.font_size();
                (1..=64).contains(&size.width) && (1..=64).contains(&size.height)
            })
            .unwrap_or_else(Picker::halfblocks),
            PixelMode::Monochrome => Picker::halfblocks(),
        };
        let decode_size = if picker.protocol_type() == ProtocolType::Halfblocks {
            CHARACTER_IMAGE_SIZE
        } else {
            NATIVE_IMAGE_SIZE
        };
        let (requests, incoming) = mpsc::sync_channel::<(String, Url)>(8);
        let (done, updates) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("tweetctl-image-loader".into())
            .spawn(move || {
                let client = http_client().ok();
                while let Ok((key, url)) = incoming.recv() {
                    let thumbnail = client
                        .as_ref()
                        .and_then(|client| download(client, url, decode_size));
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
            picker,
            mode,
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        for (key, image) in self.updates.try_iter() {
            self.completed.push_back(key.clone());
            self.cache.insert(
                key,
                image.map_or(Thumbnail::Unavailable, |source| Thumbnail::Ready {
                    source,
                    encoded: None,
                }),
            );
            changed = true;
        }
        let capacity = if self.picker.protocol_type() == ProtocolType::Halfblocks {
            MAX_PREVIEWS
        } else {
            MAX_NATIVE_PREVIEWS
        };
        while self.completed.len() > capacity {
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
                let size = raster_size(preview, frame, self.mode);
                if size == frame.dimensions() {
                    paint_raster(buffer, preview, frame, self.mode);
                } else {
                    let raster =
                        imageops::resize(frame, size.0, size.1, imageops::FilterType::Triangle);
                    paint_raster(buffer, preview, &raster, self.mode);
                }
                continue;
            }
            let Some(poster) = preview.poster.as_deref() else {
                if preview.row == 0 {
                    placeholder(buffer, preview.area, "Video preview · v Play");
                }
                continue;
            };
            if !self.cache.contains_key(poster)
                && let Some(url) = preview.kind.url(poster)
            {
                match self.requests.try_send((poster.to_owned(), url)) {
                    Ok(()) => {
                        self.cache.insert(poster.to_owned(), Thumbnail::Loading);
                    }
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => {
                        if preview.kind == ImageKind::Media && preview.row == 0 {
                            placeholder(buffer, preview.area, "Image unavailable");
                        }
                        continue;
                    }
                }
            }
            match self.cache.get_mut(poster) {
                Some(Thumbnail::Ready { source, encoded }) => {
                    let size = Size::new(preview.area.width, preview.height);
                    if encoded
                        .as_ref()
                        .is_some_and(|(previous, _)| *previous != size)
                    {
                        *encoded = None;
                    }
                    let (_, image) = encoded.get_or_insert_with(|| {
                        (
                            size,
                            EncodedPreview::new(&self.picker, preview, source, self.mode),
                        )
                    });
                    image.paint(buffer, preview, self.mode);
                }
                Some(Thumbnail::Unavailable)
                    if preview.kind == ImageKind::Media && preview.row == 0 =>
                {
                    placeholder(buffer, preview.area, "Image unavailable");
                }
                None | Some(Thumbnail::Loading)
                    if preview.kind == ImageKind::Media && preview.row == 0 =>
                {
                    placeholder(buffer, preview.area, "Loading image…");
                }
                _ => {}
            }
        }
    }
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

fn https_image_url(raw: &str) -> Option<Url> {
    let mut url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

pub(super) fn avatar_url(raw: &str) -> Option<Url> {
    let mut url = https_image_url(raw)?;
    let mut segments = url.path_segments()?;
    match (
        url.host_str()?,
        segments.next()?,
        segments.next()?,
        segments.next()?,
    ) {
        ("pbs.twimg.com", "profile_images", id, file) if !id.is_empty() && !file.is_empty() => {}
        ("abs.twimg.com" | "pbs.twimg.com", "sticky", "default_profile_images", file)
            if !file.is_empty() => {}
        _ => return None,
    }
    if segments.next().is_some() {
        return None;
    }
    url.set_query(None);
    Some(url)
}

fn media_url(raw: &str) -> Option<Url> {
    let mut url = https_image_url(raw)?;
    if url.host_str() != Some("pbs.twimg.com") {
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
    Some(url)
}

fn download(client: &Client, url: Url, decode_size: (u32, u32)) -> Option<RgbImage> {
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
    decode(&bytes, decode_size)
}

fn decode(bytes: &[u8], (width, height): (u32, u32)) -> Option<RgbImage> {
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
    let image = if image.width() > width || image.height() > height {
        image.resize(width, height, imageops::FilterType::Lanczos3)
    } else {
        image
    };
    Some(image.into_rgb8())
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

fn raster_size(preview: &ImageRows, image: &RgbImage, mode: PixelMode) -> (u32, u32) {
    let (source_width, source_height) = image.dimensions();
    let (samples_x, samples_y) = mode.samples();
    let max_width = u32::from(preview.area.width).min(source_width) * samples_x;
    let max_height = u32::from(preview.height) * samples_y;
    let width = max_width.min((max_height * source_width / source_height).max(1));
    let height = (width * source_height / source_width).clamp(1, max_height);
    (width, height)
}

fn paint_raster(buffer: &mut Buffer, preview: &ImageRows, image: &RgbImage, mode: PixelMode) {
    let (samples_x, samples_y) = mode.samples();
    let color = |Rgb([r, g, b]): &Rgb<u8>| Color::Rgb(*r, *g, *b);
    for offset in 0..preview.area.height {
        let y = samples_y * u32::from(preview.row + offset);
        if y >= image.height() {
            break;
        }
        for column in 0..image.width().div_ceil(samples_x) {
            if let Some(cell) =
                buffer.cell_mut((preview.area.x + column as u16, preview.area.y + offset))
            {
                let x = column * samples_x;
                match mode {
                    PixelMode::Color => {
                        let top = image.get_pixel(x, y);
                        let bottom = image.get_pixel(x, (y + 1).min(image.height() - 1));
                        cell.set_char('▀').set_fg(color(top)).set_bg(color(bottom));
                    }
                    PixelMode::Monochrome => {
                        cell.set_char(braille(image, x, y));
                    }
                }
            }
        }
    }
}

fn braille(image: &RgbImage, x: u32, y: u32) -> char {
    // Stagger the luminance thresholds while mapping samples to Unicode braille dot positions.
    let dots = [
        [(0, 16), (3, 144)],
        [(1, 208), (4, 80)],
        [(2, 112), (5, 240)],
        [(6, 176), (7, 48)],
    ];
    let mut pattern = 0;
    for (dy, row) in (0..).zip(dots) {
        for (dx, (dot, threshold)) in (0..).zip(row) {
            if image
                .get_pixel_checked(x + dx, y + dy)
                .is_some_and(|pixel| pixel.to_luma()[0] >= threshold)
            {
                pattern |= 1 << dot;
            }
        }
    }
    char::from_u32(0x2800 + pattern).unwrap_or(' ')
}

#[cfg(test)]
mod tests {
    use image::ImageFormat;

    use super::{
        Buffer, CHARACTER_IMAGE_SIZE, Client, Color, Cursor, EncodedPreview, ImageKind, ImageRows,
        NATIVE_IMAGE_SIZE, Picker, PixelMode, ProtocolType, Rect, Rgb, RgbImage, Url, avatar_url,
        decode, download, media_url, paint_raster, raster_size,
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
        let thumbnail = download(&client, Url::parse(&url).unwrap(), CHARACTER_IMAGE_SIZE).unwrap();
        worker.join().unwrap();

        let area = Rect::new(2, 3, 1, 1);
        let mut buffer = Buffer::empty(area);
        paint_raster(
            &mut buffer,
            &ImageRows {
                kind: ImageKind::Media,
                poster: Some(url),
                video: None,
                post: 0,
                row: 0,
                area,
                height: 1,
            },
            &thumbnail,
            PixelMode::Color,
        );
        let cell = &buffer[(2, 3)];
        assert_eq!(cell.symbol(), "▀");
        assert_eq!(cell.fg, Color::Rgb(240, 10, 20));
        assert_eq!(cell.bg, Color::Rgb(10, 20, 240));
    }

    #[test]
    fn large_photos_retain_detail_for_wide_terminal_previews() {
        let photo = RgbImage::from_pixel(800, 400, Rgb([90, 120, 160]));
        let mut png = Cursor::new(Vec::new());
        photo.write_to(&mut png, ImageFormat::Png).unwrap();
        let source = decode(png.get_ref(), CHARACTER_IMAGE_SIZE).unwrap();
        assert_eq!(source.dimensions(), (192, 96));
        assert_eq!(
            decode(png.get_ref(), NATIVE_IMAGE_SIZE)
                .unwrap()
                .dimensions(),
            (800, 400)
        );

        let preview = ImageRows {
            kind: ImageKind::Media,
            poster: None,
            video: None,
            post: 0,
            row: 0,
            area: Rect::new(0, 0, 96, 24),
            height: 24,
        };
        assert_eq!(raster_size(&preview, &source, PixelMode::Color), (96, 48));
        assert_eq!(
            raster_size(&preview, &source, PixelMode::Monochrome),
            (192, 96)
        );
    }

    #[test]
    fn ratatui_image_renders_the_visible_slice_using_the_selected_protocol() {
        let source = RgbImage::from_fn(20, 60, |_, y| match y / 20 {
            0 => Rgb([255, 0, 0]),
            1 => Rgb([0, 255, 0]),
            _ => Rgb([0, 0, 255]),
        });
        let preview = ImageRows {
            kind: ImageKind::Media,
            poster: None,
            video: None,
            post: 0,
            row: 1,
            area: Rect::new(0, 1, 2, 1),
            height: 3,
        };
        let mut picker = Picker::halfblocks();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 3));
        let image = EncodedPreview::new(&picker, &preview, &source, PixelMode::Color);
        image.paint(&mut buffer, &preview, PixelMode::Color);
        assert!(matches!(image, EncodedPreview::Graphics(_)));
        let Color::Rgb(red, green, blue) = buffer[(0, 1)].bg else {
            panic!("Expected the visible slice to contain image pixels");
        };
        assert!(
            green > red && green > blue,
            "Expected the middle of the image"
        );
        assert_eq!(buffer[(0, 0)].bg, Color::Reset);
        assert_eq!(buffer[(0, 2)].bg, Color::Reset);

        for (protocol, sequence) in [
            (ProtocolType::Kitty, "\x1b_G"),
            (ProtocolType::Sixel, "\x1bP"),
            (ProtocolType::Iterm2, "]1337;File="),
        ] {
            picker.set_protocol_type(protocol);
            buffer.reset();
            let image = EncodedPreview::new(&picker, &preview, &source, PixelMode::Color);
            image.paint(&mut buffer, &preview, PixelMode::Color);
            assert!(buffer[(0, 1)].symbol().contains(sequence), "{protocol:?}");
            assert_eq!(buffer[(0, 0)].symbol(), " ");
            assert_eq!(buffer[(0, 2)].symbol(), " ");
        }
    }

    #[test]
    fn monochrome_previews_preserve_subcell_detail_when_scrolled() {
        let image = RgbImage::from_fn(
            2,
            8,
            |x, y| Rgb([if x == 0 && y >= 4 { 255 } else { 0 }; 3]),
        );
        let area = Rect::new(2, 3, 1, 1);
        let mut buffer = Buffer::empty(area);
        paint_raster(
            &mut buffer,
            &ImageRows {
                kind: ImageKind::Media,
                poster: None,
                video: None,
                post: 0,
                row: 1,
                area,
                height: 2,
            },
            &image,
            PixelMode::Monochrome,
        );
        let cell = &buffer[(2, 3)];
        assert_eq!(cell.symbol(), "⡇");
        assert_eq!(cell.fg, Color::Reset);
        assert_eq!(cell.bg, Color::Reset);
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

    #[test]
    fn restricts_avatar_requests_to_profile_paths_on_x_image_hosts() {
        let profile = "https://pbs.twimg.com/profile_images/123/avatar_normal.jpg";
        assert_eq!(
            avatar_url(&format!("{profile}?extra=1#avatar"))
                .unwrap()
                .as_str(),
            profile
        );
        let default =
            "https://abs.twimg.com/sticky/default_profile_images/default_profile_normal.png";
        assert_eq!(avatar_url(default).unwrap().as_str(), default);
        for invalid in [
            "http://pbs.twimg.com/profile_images/123/avatar.jpg",
            "https://pbs.twimg.com.evil.example/profile_images/123/avatar.jpg",
            "https://user@pbs.twimg.com/profile_images/123/avatar.jpg",
            "https://pbs.twimg.com:8443/profile_images/123/avatar.jpg",
            "https://pbs.twimg.com/media/avatar.jpg",
            "https://abs.twimg.com/profile_images/123/avatar.jpg",
        ] {
            assert!(avatar_url(invalid).is_none(), "Accepted {invalid}");
        }
    }
}
