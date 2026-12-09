use std::{
    io,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use image::RgbImage;
use reqwest::Url;

use crate::error::{Error, Result};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 36;
const FRAME_BYTES: usize = (WIDTH * HEIGHT * 3) as usize;

pub(super) struct Playback {
    post: usize,
    source: String,
    child: Child,
    frames: Receiver<RgbImage>,
    current: Option<RgbImage>,
}

pub(super) enum Update {
    Idle,
    Frame,
    Finished,
    Failed,
}

impl Playback {
    pub(super) fn start(post: usize, source: &str) -> Result<Self> {
        let url =
            source_url(source).ok_or_else(|| Error::input("This video source is unavailable."))?;
        let child = Command::new("ffmpeg")
            .args([
                "-hide_banner", "-loglevel", "error", "-nostdin", "-rw_timeout", "8000000",
                "-protocol_whitelist", "https,tls,tcp,crypto,httpproxy",
                "-tls_verify", "1", "-re", "-i", url.as_str(),
                "-map", "0:v:0", "-an", "-sn", "-dn", "-t", "30", "-vf",
                "fps=10,scale=64:36:force_original_aspect_ratio=decrease,pad=64:36:(ow-iw)/2:(oh-ih)/2,setsar=1",
                "-pix_fmt", "rgb24", "-c:v", "rawvideo", "-threads:v", "1", "-f", "rawvideo", "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => Error::api("Video previews need ffmpeg on PATH."),
                _ => Error::api(format!("Could not start video playback: {error}")),
            })?;

        let (send, frames) = mpsc::sync_channel(2);
        let mut playback = Self {
            post,
            source: source.to_owned(),
            child,
            frames,
            current: None,
        };
        let mut output = playback
            .child
            .stdout
            .take()
            .ok_or_else(|| Error::api("Could not open the video frame stream."))?;
        thread::Builder::new()
            .name("tweetctl-video-frames".into())
            .spawn(move || {
                while let Some(image) = read_frame(&mut output) {
                    if send.send(image).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| Error::api("Could not start the video frame reader."))?;
        Ok(playback)
    }

    pub(super) fn poll(&mut self) -> Update {
        match self.frames.try_recv() {
            Ok(frame) => {
                self.current = Some(frame);
                for newer in self.frames.try_iter().take(2) {
                    self.current = Some(newer);
                }
                Update::Frame
            }
            Err(TryRecvError::Empty) => Update::Idle,
            Err(TryRecvError::Disconnected) => match self.child.try_wait() {
                Ok(None) => Update::Idle,
                Ok(Some(status)) if status.success() && self.current.is_some() => Update::Finished,
                _ => Update::Failed,
            },
        }
    }

    pub(super) fn matches(&self, post: usize, source: Option<&str>) -> bool {
        self.post == post && source == Some(self.source.as_str())
    }

    pub(super) fn frame(&self, post: usize, source: Option<&str>) -> Option<&RgbImage> {
        self.current.as_ref().filter(|_| self.matches(post, source))
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn source_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("video.twimg.com" | "video-s.twimg.com")
        )
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.path().ends_with(".mp4") || url.path().ends_with(".m3u8")))
    .then_some(url)
}

fn read_frame(input: &mut impl io::Read) -> Option<RgbImage> {
    let mut pixels = vec![0; FRAME_BYTES];
    input.read_exact(&mut pixels).ok()?;
    RgbImage::from_raw(WIDTH, HEIGHT, pixels)
}

#[cfg(test)]
mod tests {
    use super::{FRAME_BYTES, HEIGHT, WIDTH, read_frame, source_url};

    #[test]
    fn only_accepts_https_video_cdn_sources() {
        for url in [
            "https://video.twimg.com/tweet_video/fixture.mp4",
            "https://video-s.twimg.com/ext_tw_video/42/pu/pl/fixture.m3u8?tag=1",
        ] {
            assert!(source_url(url).is_some(), "{url}");
        }
        for url in [
            "https://video.twimg.com/tweet_video/fixture.jpg",
            "https://video.twimg.com.example.com/fixture.mp4",
            "http://video.twimg.com/fixture.mp4",
            "https://video.twimg.com:8080/fixture.mp4",
            "blob:https://x.com/fixture",
            "file:///tmp/fixture.mp4",
        ] {
            assert!(source_url(url).is_none(), "{url}");
        }
    }

    #[test]
    fn reads_rgb_frames_without_rendering_a_truncated_frame() {
        let bytes = [
            vec![8; FRAME_BYTES],
            vec![210; FRAME_BYTES],
            vec![1; FRAME_BYTES - 1],
        ]
        .concat();
        let mut input = bytes.as_slice();
        let first = read_frame(&mut input).unwrap();
        let second = read_frame(&mut input).unwrap();
        assert_eq!(first.dimensions(), (WIDTH, HEIGHT));
        assert_eq!(first.get_pixel(0, 0).0, [8; 3]);
        assert_eq!(second.get_pixel(0, 0).0, [210; 3]);
        assert!(read_frame(&mut input).is_none());
    }
}
