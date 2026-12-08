const extension = globalThis.browser ?? globalThis.chrome;

// This function is injected into the selected tab without access to this file's scope.
function readPosts(expectedOrigin) {
  if (location.origin !== expectedOrigin) {
    return [];
  }
  const timeline = document.querySelector('main [data-testid="primaryColumn"]');
  const posts = new Map();
  for (const article of timeline?.querySelectorAll('article[data-testid="tweet"]') ?? []) {
    const time = article.querySelector('time[datetime]');
    const link = time?.closest('a[href]');
    if (!link) {
      continue;
    }
    const url = new URL(link.href);
    const status = /^\/([a-zA-Z0-9_]{1,15})\/status\/([0-9]{1,20})\/?$/.exec(url.pathname);
    if (url.origin !== expectedOrigin || !status || posts.has(status[2])) {
      continue;
    }
    const text = article.querySelector('[data-testid="tweetText"]')?.innerText ?? '';
    posts.set(status[2], {
      id: status[2],
      handle: status[1],
      text,
      timestamp: time.dateTime,
    });
    if (posts.size === 50) {
      break;
    }
  }
  return [...posts.values()];
}

extension.action.onClicked.addListener(async (tab) => {
  const tabId = tab.id;
  if (tabId === undefined) {
    return;
  }
  try {
    const origin = tab.url ? new URL(tab.url).origin : '';
    if (origin !== 'https://x.com' && origin !== 'https://twitter.com') {
      throw new Error('Open your X timeline and try again.');
    }
    const [page] = await extension.scripting.executeScript({
      target: {tabId},
      func: readPosts,
      args: [origin],
    });
    const posts = page?.result;
    if (!posts?.length) {
      throw new Error('No posts found. Wait for your X timeline to load and try again.');
    }
    let response;
    try {
      response = await extension.runtime.sendNativeMessage('com.tweetctl.browser_import', {posts});
    } catch {
      throw new Error('Could not reach Tweetctl. Run tweetctl browser-setup again and reload the extension.');
    }
    if (!response?.ok) {
      throw new Error(response?.error ?? 'Tweetctl did not accept the posts.');
    }
    await extension.action.setBadgeText({tabId, text: 'OK'});
    await extension.action.setTitle({tabId, title: `Sent ${posts.length} loaded posts to Tweetctl`});
  } catch (error) {
    await extension.action.setBadgeText({tabId, text: '!'});
    await extension.action.setTitle({tabId, title: error.message});
  }
});
