const extension = globalThis.browser ?? globalThis.chrome;
const actionTitle = 'Connect this X tab to Tweetctl';
const xOrigins = ['https://x.com', 'https://twitter.com'];
const xPages = xOrigins.map(origin => `${origin}/*`);
const retryAlarm = 'tweetctl-connect';
let connection = null;

// This function runs in the authorized tab and cannot access the extension's scope.
function readPosts(origin, path, seenIds, movement) {
  if (location.origin !== origin || location.pathname + location.search !== path) {
    return null;
  }
  if (movement === 'top' && window.scrollY > 0) {
    window.scrollTo({top: 0, behavior: 'instant'});
    return [];
  }
  const timeline = document.querySelector('main [data-testid="primaryColumn"]');
  const seen = new Set(seenIds);
  const posts = [];
  const tweet = 'article[data-testid="tweet"]';
  const authorRow = '[data-testid="User-Name"]';
  const tweetText = '[data-testid="tweetText"]';
  const statusPath = /^\/([a-zA-Z0-9_]{1,15})\/status\/([0-9]{1,20})\/?$/;
  const profilePath = /^\/([a-zA-Z0-9_]{1,15})\/?$/;
  const clip = (value, length) => [...value].slice(0, length).join('');
  const inPost = (element, article, quote) => element.closest(tweet) === article && !quote?.contains(element);
  const postElement = (article, selector, quote) => [...article.querySelectorAll(selector)]
    .find(element => inPost(element, article, quote));
  const postLink = (link) => link?.origin === origin ? statusPath.exec(link.pathname) : null;
  const profileHandle = (link) => link?.origin === origin ? profilePath.exec(link.pathname)?.[1] : null;
  const authorName = (row, handle) => {
    const links = row?.querySelectorAll('a[href]') ?? [];
    const username = handle.toLowerCase();
    for (const link of links) {
      const name = link.innerText.trim();
      if (profileHandle(link)?.toLowerCase() === username && name && name.toLowerCase() !== `@${username}`) {
        return clip(name, 120);
      }
    }
    return null;
  };
  const quoteCard = (article) => {
    const explicit = [...article.querySelectorAll('[data-testid="quoteTweet"], article[data-testid="tweet"]')]
      .find(card => card.matches(tweet) || card.querySelector(authorRow));
    if (explicit) return explicit;
    const header = article.querySelector(authorRow);
    return [...article.querySelectorAll('[role="link"]')]
      .find(card => card.tagName !== 'A' && !card.contains(header) && card.querySelector(authorRow));
  };
  const readQuote = (card) => {
    if (!card) return null;
    const row = card.querySelector(authorRow);
    const links = [...card.querySelectorAll('a[href]')];
    const timestamp = card.querySelector('time[datetime]');
    const timeStatus = postLink(timestamp?.closest('a[href]'));
    const handle = timeStatus?.[1]
      ?? [...(row?.querySelectorAll('a[href]') ?? [])].map(profileHandle).find(Boolean);
    if (!handle) return null;
    const status = timeStatus ?? links.map(postLink).find(match => match?.[1].toLowerCase() === handle.toLowerCase());
    const body = card.querySelector(tweetText) ?? [...card.querySelectorAll('div[lang][dir]')].find(element => !row?.contains(element));
    return {id: status?.[2] ?? null, handle, text: clip(body?.innerText.trim() ?? '', 400)};
  };
  const avatarContainer = '[data-testid^="UserAvatar-Container-"]';
  const avatarScope = `:is([data-testid="Tweet-User-Avatar"], ${avatarContainer})`;
  const avatarElements = `${avatarScope}[style*="background-image"], ${avatarScope} :is(img, [style*="background-image"])`;
  const avatarSource = /^https:\/\/(?:pbs\.twimg\.com\/profile_images|(?:pbs|abs)\.twimg\.com\/sticky\/default_profile_images)\//;
  const readAvatar = (article, handle, quote) => {
    const ownerId = `useravatar-container-${handle.toLowerCase()}`;
    const authorPath = new RegExp(`^/${handle}(?:/photo)?/?$`, 'i');
    for (const element of article.querySelectorAll(avatarElements)) {
      if (!inPost(element, article, quote)) {
        continue;
      }
      const profile = element.closest('a[href]');
      const containerId = element.closest(avatarContainer)?.getAttribute('data-testid')?.toLowerCase();
      const matchesAuthor = profile
        ? profile.origin === origin && authorPath.test(profile.pathname)
        : containerId === ownerId;
      if (matchesAuthor) {
        const background = /^url\(["']?([^"')]+)["']?\)$/.exec(element.style?.backgroundImage ?? '')?.[1];
        const url = [element.currentSrc, element.src, background].find(source => source && avatarSource.test(source));
        if (url) {
          return url;
        }
      }
    }
    return null;
  };
  const exactCount = (value) => {
    if (!/^(?:\d+|\d{1,3}(?:[,. '’]\d{3})+)$/.test(value)) {
      return null;
    }
    const count = Number(value.replace(/\D/g, ''));
    return Number.isSafeInteger(count) ? count : null;
  };
  const readCount = (button) => {
    if (!button) {
      return null;
    }
    const label = (button.getAttribute('aria-label') ?? '').normalize('NFKC');
    const numbers = [...label.matchAll(/\d+(?:[,. '’]\d+)*/g)];
    if (numbers.length === 1) {
      const [digits] = numbers[0];
      const suffix = label.slice(numbers[0].index + digits.length).trimStart();
      // The accessibility label can provide the full count even when the button shows a rounded value.
      const count = exactCount(digits);
      if (count !== null && !/^(?:[KMBT]\b|mil\b|[千萬万億亿兆+])/i.test(suffix)) {
        return {count};
      }
    }
    const counter = button.querySelector('[data-testid="app-text-transition-container"]');
    const display = (counter?.innerText ?? button.innerText ?? '').trim().normalize('NFKC');
    const count = exactCount(display);
    if (count !== null) {
      return {count};
    }
    return /^\p{Nd}[\p{Nd}.,٫٬'’ ]{0,15}(?:[\p{L}\p{M}.]{1,8})?\+?$/u.test(display) ? {display} : null;
  };
  const playableUrl = (source) => {
    if (!source?.startsWith('https://video.twimg.com/') && !source?.startsWith('https://video-s.twimg.com/')) {
      return null;
    }
    const url = new URL(source);
    return /\.(mp4|m3u8)$/.test(url.pathname) ? url : null;
  };
  let videoResources;
  for (const article of timeline?.querySelectorAll(tweet) ?? []) {
    if (article.parentElement?.closest(tweet)) {
      continue;
    }
    const quote = quoteCard(article);
    const time = postElement(article, 'time[datetime]', quote);
    const status = postLink(time?.closest('a[href]'));
    if (!status || seen.has(status[2])) {
      continue;
    }
    seen.add(status[2]);
    const images = new Map();
    for (const element of article.querySelectorAll('img[src*="pbs.twimg.com/media/"], [data-testid="tweetPhoto"] img, [data-testid="videoPlayer"] img, video[poster]')) {
      if (!inPost(element, article, quote)) {
        continue;
      }
      const source = element.poster || element.currentSrc || element.src;
      if (!source?.startsWith('https://pbs.twimg.com/')) {
        continue;
      }
      const image = new URL(source);
      if (!/^\/(media|ext_tw_video_thumb|tweet_video_thumb|amplify_video_thumb)\//.test(image.pathname)) {
        continue;
      }
      images.set(image.pathname, {
        url: image.href,
        width: element.naturalWidth || element.videoWidth || 0,
        height: element.naturalHeight || element.videoHeight || 0,
      });
      if (images.size === 4) {
        break;
      }
    }
    const player = postElement(article, 'video', quote);
    const poster = [...images.values()].find(image => /\/(ext_tw_video_thumb|tweet_video_thumb|amplify_video_thumb)\//.test(image.url))
      ?? [...images.values()].find(image => image.url === player?.poster);
    let source = playableUrl(player?.currentSrc) ?? playableUrl(player?.src)
      ?? playableUrl(player?.querySelector('source')?.src);
    if (!source && poster) {
      const match = /^\/(ext_tw_video|amplify_video)_thumb\/(\d+)\//.exec(new URL(poster.url).pathname);
      if (match) {
        videoResources ??= performance.getEntriesByType('resource').map(entry => playableUrl(entry.name)).filter(Boolean);
        const path = `/${match[1]}/${match[2]}/`;
        // The asset ID ties observed playlists to this video, even when the player uses a blob URL.
        source = videoResources.find(url => url.pathname.startsWith(path) && url.pathname.endsWith('.m3u8'))
          ?? videoResources.find(url => url.pathname.startsWith(path) && url.pathname.endsWith('.mp4'));
      }
    }
    let video = null;
    if (source) {
      video = {
        url: source.href,
        poster: poster?.url ?? null,
        width: player?.videoWidth || poster?.width || 0,
        height: player?.videoHeight || poster?.height || 0,
      };
      if (poster) {
        images.delete(new URL(poster.url).pathname);
      }
    }
    const context = postElement(article, '[data-testid="socialContext"], [data-testid="replyingTo"]', quote);
    posts.push({
      id: status[2],
      handle: status[1],
      text: postElement(article, tweetText, quote)?.innerText ?? '',
      timestamp: time.dateTime,
      avatarUrl: readAvatar(article, status[1], quote),
      likes: readCount(postElement(article, '[data-testid="like"], [data-testid="unlike"]', quote)),
      details: {
        name: authorName(postElement(article, authorRow, quote), status[1]),
        context: clip(context?.innerText.trim() ?? '', 240) || null,
        quote: readQuote(quote),
        replies: readCount(postElement(article, '[data-testid="reply"]', quote)),
        reposts: readCount(postElement(article, '[data-testid="retweet"], [data-testid="unretweet"]', quote)),
        views: readCount(postElement(article, '[data-testid="impressions"], a[href*="/status/"][href$="/analytics"]', quote)),
      },
      images: [...images.values()],
      video,
    });
    if (posts.length === 50) {
      break;
    }
  }
  if (movement === 'next' && posts.length === 0) {
    window.scrollBy({top: Math.max(1, Math.floor(window.innerHeight * 0.7)), behavior: 'instant'});
  }
  return posts;
}

async function readPage(session, movement, seenIds = session.seenIds) {
  const [page] = await extension.scripting.executeScript({
    target: {tabId: session.tabId},
    func: readPosts,
    args: [session.url.origin, session.url.pathname + session.url.search, seenIds, movement],
  });
  if (!Array.isArray(page?.result)) {
    throw new Error('The X tab changed. Return to the timeline to reconnect.');
  }
  return page.result;
}

async function readInitialPage(session, movement = null) {
  for (let attempt = 0; attempt < 5 && connection === session; attempt++) {
    const posts = await readPage(session, movement, []);
    if (posts.length || attempt === 4) {
      return posts;
    }
    await new Promise(resolve => setTimeout(resolve, 350));
  }
  return [];
}

async function reloadTab(session) {
  const {tabId} = session;
  let onUpdated;
  let timeout;
  const loaded = new Promise((resolve, reject) => {
    onUpdated = (updatedId, change) => {
      if (updatedId === tabId && change.status === 'complete') {
        resolve();
      }
    };
    extension.tabs.onUpdated.addListener(onUpdated);
    timeout = setTimeout(() => reject(new Error('The X tab took too long to reload.')), 20_000);
  });
  try {
    await Promise.all([loaded, extension.tabs.reload(tabId)]);
  } finally {
    clearTimeout(timeout);
    extension.tabs.onUpdated.removeListener(onUpdated);
  }
}

async function loadNextPage(session) {
  // Read newly mounted posts before each small scroll so virtualized cards are not skipped.
  for (let attempt = 0; attempt <= 14; attempt++) {
    if (connection !== session) {
      return [];
    }
    const movement = attempt > 0 && attempt <= 10 ? 'next' : null;
    const posts = await readPage(session, movement);
    if (posts.length || attempt === 14) {
      return posts;
    }
    await new Promise(resolve => setTimeout(resolve, 350));
  }
}

async function badge(tabId, text, title) {
  try {
    await extension.action.setBadgeText({tabId, text});
    await extension.action.setTitle({tabId, title});
  } catch {
    // A tab can close while feedback is being updated.
  }
}

function disconnect(session) {
  if (connection === session) {
    connection = null;
    session.port.disconnect();
  }
}

function sendPage(session, posts) {
  if (connection === session) {
    const payload = session.includeLikes && session.includeDetails ? posts : posts.map(({likes, details, ...post}) => ({
      ...post,
      ...(session.includeLikes ? {likes} : {}),
      ...(session.includeDetails ? {details} : {}),
    }));
    session.port.postMessage({posts: payload});
    session.seenIds = session.seenIds.concat(posts.map(post => post.id)).slice(-500);
  }
}

async function connectTab(tab, manual = false) {
  const tabId = tab.id;
  if (tabId === undefined || (!manual && connection)) {
    return;
  }
  let session;
  try {
    const url = tab.url ? new URL(tab.url) : null;
    if (!xOrigins.includes(url?.origin)) {
      throw new Error('Open your X timeline and try again.');
    }
    if (connection) {
      const previous = connection;
      disconnect(previous);
      if (previous.tabId !== tabId) {
        void badge(previous.tabId, '', actionTitle);
      }
    }
    const port = extension.runtime.connectNative('com.tweetctl.browser_import');
    session = {tabId, url, port, seenIds: []};
    connection = session;
    let attached = false;
    let requestedSnapshot = false;
    port.onDisconnect.addListener(() => {
      const reason = extension.runtime.lastError?.message || port.error?.message;
      if (connection === session) {
        connection = null;
        if (manual && !attached) {
          void badge(tabId, '!', reason ?? 'Could not connect to Tweetctl. Check browser-setup and start the terminal timeline.');
        } else {
          void badge(tabId, '', actionTitle);
        }
      }
    });
    port.onMessage.addListener(async (message) => {
      if (connection !== session) {
        return;
      }
      try {
        if (message.snapshot && !requestedSnapshot) {
          requestedSnapshot = true;
          session.includeLikes = message.includeLikes === true;
          session.includeDetails = message.includeDetails === true;
          const posts = await readInitialPage(session);
          if (!posts.length) {
            throw new Error('No posts found. Wait for your X timeline to load and try again.');
          }
          sendPage(session, posts);
        } else if (message.ok && requestedSnapshot) {
          attached = true;
          await badge(tabId, 'OK', 'Connected. Scroll in Tweetctl to load more posts.');
        } else if (message.next && attached) {
          sendPage(session, await loadNextPage(session));
        } else if (message.refresh && attached) {
          session.refreshing = true;
          try {
            await reloadTab(session);
            const posts = await readInitialPage(session, 'top');
            if (posts.length) {
              session.seenIds = [];
            }
            sendPage(session, posts);
          } finally {
            session.refreshing = false;
          }
        } else {
          throw new Error(message.error ?? 'Tweetctl rejected the browser connection.');
        }
      } catch (error) {
        if (connection === session) {
          disconnect(session);
          if (manual || attached) {
            await badge(tabId, '!', error.message);
          }
        }
      }
    });
    port.postMessage({connect: true});
  } catch (error) {
    if (session) {
      disconnect(session);
    }
    if (manual) {
      await badge(tabId, '!', error.message);
    }
  }
}

async function connectAvailableTab() {
  if (connection) {
    return;
  }
  try {
    const tabs = await extension.tabs.query({url: xPages, status: 'complete'});
    const available = tabs.filter(tab => !tab.discarded && tab.url);
    const isHome = tab => /^\/(?:home\/?)?$/.test(new URL(tab.url).pathname);
    available.sort((a, b) => Number(isHome(b)) - Number(isHome(a))
      || Number(b.active) - Number(a.active) || (b.lastAccessed ?? 0) - (a.lastAccessed ?? 0));
    if (available[0]) {
      await connectTab(available[0]);
    }
  } catch (error) {
    console.warn('Could not find an X tab for Tweetctl:', error);
  }
}

async function ensureRetryAlarm() {
  try {
    if (!await extension.alarms.get(retryAlarm)) {
      await extension.alarms.create(retryAlarm, {periodInMinutes: 0.5});
    }
  } catch (error) {
    console.warn('Could not schedule Tweetctl reconnection:', error);
  }
}

function startAutoConnect() {
  void ensureRetryAlarm();
  void connectAvailableTab();
}

extension.action.onClicked.addListener(tab => connectTab(tab, true));
extension.runtime.onInstalled.addListener(startAutoConnect);
extension.runtime.onStartup.addListener(startAutoConnect);
extension.alarms.onAlarm.addListener(alarm => {
  if (alarm.name === retryAlarm) {
    void connectAvailableTab();
  }
});
extension.tabs.onActivated.addListener(() => void connectAvailableTab());
extension.tabs.onRemoved.addListener((tabId) => {
  if (connection?.tabId === tabId) {
    disconnect(connection);
    void connectAvailableTab();
  }
});
extension.tabs.onUpdated.addListener((tabId, change, tab) => {
  if (connection?.tabId === tabId && connection.refreshing) {
    return;
  }
  if (connection?.tabId === tabId && (change.status === 'loading' || change.url)) {
    disconnect(connection);
    void badge(tabId, '', actionTitle);
  }
  if ((change.status === 'complete' || change.url) && tab.status === 'complete'
      && xOrigins.some(origin => tab.url?.startsWith(`${origin}/`))) {
    void connectTab(tab);
  }
});
