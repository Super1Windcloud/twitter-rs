use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{
    client::{self, PageRequest, Reaction, XClient, item_id},
    error::{Error, Result},
    local::{FilterConfig, RateLimit, filter_tweets},
    web::{Credentials, Web},
};

pub(crate) type Page = (Vec<Value>, Option<String>);

pub(crate) enum Interaction {
    React(Reaction),
    Reply(String),
}

pub(crate) enum Request {
    Page(Option<String>),
    Interact {
        id: String,
        interaction: Interaction,
    },
}

pub(crate) enum Response {
    Page(Result<Page>),
    Interaction {
        id: String,
        interaction: Interaction,
        result: Result<()>,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Options {
    pub following: bool,
    pub count: usize,
    pub include_promoted: bool,
}

pub(crate) struct Settings {
    pub options: Options,
    pub rate: RateLimit,
    pub filter: Option<FilterConfig>,
}

enum Backend<'a> {
    Web(Web<'a>),
    OAuth { client: XClient<'a>, path: String },
}

enum ReadMode {
    Batch,
    Browser,
}

pub(crate) struct Reader<'a> {
    backend: Backend<'a>,
    options: Options,
}

impl<'a> Reader<'a> {
    pub(crate) fn connect(rate: &'a RateLimit, options: Options) -> Result<Self> {
        let backend = if client::token().is_none()
            && let Some(web) = Web::configured(rate)?
        {
            Backend::Web(web)
        } else {
            let client = XClient::new(rate)?;
            if options.include_promoted {
                return Err(Error::input("--include-promoted requires the X web feed."));
            }
            let me = client.me()?;
            let path = format!("users/{}/timelines/reverse_chronological", item_id(&me)?);
            Backend::OAuth { client, path }
        };
        Ok(Self { backend, options })
    }

    pub(crate) fn batch(&self, cursor: Option<&str>) -> Result<Page> {
        self.fetch(cursor, ReadMode::Batch)
    }

    fn fetch(&self, cursor: Option<&str>, mode: ReadMode) -> Result<Page> {
        let Options {
            following,
            count,
            include_promoted,
        } = self.options;
        match (&self.backend, mode) {
            (Backend::Web(web), ReadMode::Batch) => {
                web.feed(following, count, include_promoted, cursor)
            }
            (Backend::Web(web), ReadMode::Browser) => {
                web.browse_feed_page(following, count, include_promoted, cursor)
            }
            (Backend::OAuth { client, path }, _) => client.posts(
                PageRequest {
                    cursor,
                    ..PageRequest::new(path, count)
                },
                &[],
            ),
        }
    }

    fn interact(&self, id: &str, interaction: &Interaction) -> Result<()> {
        match (&self.backend, interaction) {
            (Backend::Web(web), Interaction::React(reaction)) => web.react(*reaction, id),
            (Backend::Web(web), Interaction::Reply(text)) => web.reply(id, text),
            (Backend::OAuth { client, .. }, Interaction::React(reaction)) => {
                client.act((*reaction).into(), id)
            }
            (Backend::OAuth { client, .. }, Interaction::Reply(text)) => client
                .create_post(text, Some(id), None, Vec::new())
                .map(|_| ()),
        }
    }
}

pub(crate) struct Loader {
    pub requests: SyncSender<Request>,
    pub results: Receiver<Response>,
}

impl Loader {
    pub(crate) fn start(settings: Arc<Settings>, credentials: Option<Credentials>) -> Result<Self> {
        let (requests, incoming) = mpsc::sync_channel(1);
        let (outgoing, results) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("tweetctl-feed-loader".into())
            .spawn(move || {
                let Settings {
                    options,
                    rate,
                    filter,
                } = &*settings;
                let delay = Duration::from_secs_f64(rate.request_delay.clamp(0.0, 300.0));
                let mut finished: Option<Instant> = None;
                let mut reader = None;
                while let Ok(request) = incoming.recv() {
                    if let Some(finished) = finished {
                        thread::sleep(delay.saturating_sub(finished.elapsed()));
                    }
                    let active = match &mut reader {
                        Some(active) => Ok(active),
                        empty => {
                            let active = match &credentials {
                                Some(credentials) => {
                                    Web::with_credentials(rate, credentials.clone()).map(|web| {
                                        Reader {
                                            backend: Backend::Web(web),
                                            options: *options,
                                        }
                                    })
                                }
                                None => Reader::connect(rate, *options),
                            };
                            active.map(|active| empty.insert(active))
                        }
                    };
                    let response = match request {
                        Request::Page(cursor) => Response::Page(
                            active
                                .and_then(|active| {
                                    active.fetch(cursor.as_deref(), ReadMode::Browser)
                                })
                                .map(|(posts, next)| {
                                    let posts = match filter {
                                        Some(config) => filter_tweets(posts, config),
                                        None => posts,
                                    };
                                    (posts, next)
                                }),
                        ),
                        Request::Interact { id, interaction } => {
                            let result =
                                active.and_then(|active| active.interact(&id, &interaction));
                            Response::Interaction {
                                id,
                                interaction,
                                result,
                            }
                        }
                    };
                    finished = Some(Instant::now());
                    if outgoing.send(response).is_err() {
                        break;
                    }
                }
            })
            .map_err(|err| Error::api(format!("Could not start timeline loader: {err}")))?;
        Ok(Self { requests, results })
    }
}
