/// Seek-based YouTube ad-skipper (inspired by lusieakiquata/yt-lite)
/// + Fullscreen Karaoke CSS + HUD (logo & NEXT marquee) + song-ended detector.
pub fn player_yt_init_script(port: u16) -> String {
    PLAYER_YT_INIT_SCRIPT.replace("__SENDANA_PORT__", &port.to_string())
}

pub fn controller_browse_init_script(port: u16) -> String {
    CONTROLLER_BROWSE_INIT_SCRIPT.replace("__SENDANA_PORT__", &port.to_string())
}

const PLAYER_YT_INIT_SCRIPT: &str = r#"
(function () {
  if (location.hostname !== 'www.youtube.com' && location.hostname !== 'youtube.com') return;

  window.__SENDANA_VOL = typeof window.__SENDANA_VOL === 'number' ? window.__SENDANA_VOL : 1.0;
  window.__SENDANA_NEXT_SONG = window.__SENDANA_NEXT_SONG || '';
  window.__SENDANA_ENDING_SENT = false;
  let lastMutedByAd = false;

  // 1. Fullscreen Karaoke CSS + HUD styles
  function injectStyle() {
    if (document.getElementById('sendana-karaoke-style')) return;
    const host = document.head || document.documentElement;
    if (!host) return;
    const style = document.createElement('style');
    style.id = 'sendana-karaoke-style';
    style.textContent = `
      ytd-masthead, #masthead-container, #secondary, #comments, #related, #below,
      .ytp-ad-overlay-container, .ytp-ad-message-container, ytd-action-companion-ad-renderer,
      ytd-display-ad-renderer, ytd-promoted-sparkles-web-renderer, #player-ads,
      ytd-ad-slot-renderer, ytd-in-feed-ad-layout-renderer, ytd-banner-promo-renderer,
      ytd-statement-banner-renderer, ytd-enforcement-message-view-model,
      tp-yt-paper-dialog:has(ytd-enforcement-message-view-model),
      .ytp-ce-element, .ytp-cards-teaser, .ytp-watermark { display: none !important; }
      #page-manager { margin-top: 0 !important; }
      ytd-watch-flexy { padding-top: 0 !important; }
      #primary, #primary-inner { max-width: 100vw !important; min-width: 100vw !important; margin: 0 !important; padding: 0 !important; }
      #player, #player-container-outer, #player-container-inner, .html5-video-player {
        max-width: 100vw !important; width: 100vw !important; height: 100vh !important; margin: 0 !important; padding: 0 !important;
      }
      .html5-video-container video {
        width: 100vw !important; height: 100vh !important; object-fit: contain !important;
        left: 0 !important; top: 0 !important; position: absolute !important; transform: none !important;
      }
      body, html { overflow: hidden !important; background-color: #000 !important; margin: 0 !important; padding: 0 !important; }

      #sendana-tv-logo {
        position: fixed; top: 24px; right: 32px; z-index: 2147483646;
        display: flex; align-items: center; gap: 10px; pointer-events: none;
        font-family: 'Segoe UI', Roboto, Arial, sans-serif;
        color: #fff; text-shadow: 2px 2px 4px rgba(0,0,0,0.9);
        font-weight: 800; font-size: 20px; letter-spacing: 2px; opacity: 0.9;
      }
      #sendana-tv-logo img { height: 42px; width: auto; filter: drop-shadow(0 0 8px rgba(134,220,61,0.6)); }

      #sendana-next-wrapper {
        position: fixed; bottom: 36px; right: 0; z-index: 2147483647;
        display: none; align-items: center; gap: 16px;
        background: linear-gradient(90deg, rgba(15,15,20,0.95), rgba(35,10,25,0.92));
        border-left: 5px solid #f21375; border-radius: 12px 0 0 12px;
        padding: 16px 36px; box-shadow: 0 8px 32px rgba(0,0,0,0.75);
        max-width: 70vw; pointer-events: none;
        font-family: 'Segoe UI', Roboto, Arial, sans-serif;
      }
      #sendana-next-label {
        color: #f21375; font-weight: 900; font-size: 20px; letter-spacing: 2px; white-space: nowrap;
      }
      #sendana-next-text {
        color: #fff; font-weight: 700; font-size: 22px; white-space: nowrap;
        overflow: hidden; text-overflow: ellipsis;
      }
    `;
    host.appendChild(style);
  }

  function injectHud() {
    if (!document.body) return;
    if (!document.getElementById('sendana-tv-logo')) {
      const logo = document.createElement('div');
      logo.id = 'sendana-tv-logo';
      logo.innerHTML = '<img src="http://127.0.0.1:__SENDANA_PORT__/sendana-logo.png" alt="Sendana" onerror="this.style.display=\'none\'"><span>SENDANA KTV</span>';
      document.body.appendChild(logo);
    }
    if (!document.getElementById('sendana-next-wrapper')) {
      const wrap = document.createElement('div');
      wrap.id = 'sendana-next-wrapper';
      wrap.innerHTML = '<div id="sendana-next-label">NEXT:</div><div id="sendana-next-text"></div>';
      document.body.appendChild(wrap);
    }
  }

  // 2. Seek-based Ad Skipper (fast loop, yt-lite style)
  function skipAds() {
    const player = document.querySelector('#movie_player, .html5-video-player');
    const video = document.querySelector('video.html5-main-video, video');
    const isAd = !!(
      (player && (player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting'))) ||
      document.querySelector('.ad-showing, .ad-interrupting')
    );

    // Click any visible skip button immediately
    const skipSelectors = [
      '.ytp-skip-ad-button',
      '.ytp-ad-skip-button',
      '.ytp-ad-skip-button-modern',
      '.ytp-ad-skip-button-slot button',
      'button.ytp-ad-overlay-close-button'
    ];
    for (const sel of skipSelectors) {
      const btn = document.querySelector(sel);
      if (btn) {
        try { btn.click(); } catch (_) {}
      }
    }

    if (isAd && video) {
      if (!video.muted) {
        video.muted = true;
        lastMutedByAd = true;
      }
      if (Number.isFinite(video.duration) && video.duration > 0) {
        if (video.currentTime < video.duration - 0.1) {
          try { video.currentTime = video.duration; } catch (_) {}
        }
      } else {
        try { video.playbackRate = 16; } catch (_) {}
      }
    } else if (!isAd && video) {
      if (lastMutedByAd) {
        video.muted = false;
        lastMutedByAd = false;
      }
      if (video.playbackRate > 2) {
        try { video.playbackRate = 1; } catch (_) {}
      }
      if (Math.abs(video.volume - window.__SENDANA_VOL) > 0.01) {
        try { video.volume = window.__SENDANA_VOL; } catch (_) {}
      }
    }

    // Disable YouTube Autoplay
    const autoPlay = document.querySelector('.ytp-autonav-toggle-button');
    if (autoPlay && autoPlay.getAttribute('aria-checked') === 'true') {
      try { autoPlay.click(); } catch (_) {}
    }
  }

  // 3. Song progress / NEXT HUD / Song-ended detector
  function checkProgress() {
    const video = document.querySelector('video.html5-main-video, video');
    const isAd = document.querySelector('.ad-showing, .ad-interrupting') !== null;
    const nextWrap = document.getElementById('sendana-next-wrapper');
    const nextText = document.getElementById('sendana-next-text');

    if (!video || isAd || !Number.isFinite(video.duration) || video.duration <= 10) {
      if (nextWrap) nextWrap.style.display = 'none';
      return;
    }

    const timeLeft = video.duration - video.currentTime;
    if (timeLeft <= 90 && window.__SENDANA_NEXT_SONG) {
      if (nextText && nextText.textContent !== window.__SENDANA_NEXT_SONG) {
        nextText.textContent = window.__SENDANA_NEXT_SONG;
      }
      if (nextWrap) nextWrap.style.display = 'flex';
    } else if (nextWrap) {
      nextWrap.style.display = 'none';
    }

    if (timeLeft <= 5 && timeLeft > 0) {
      if (!window.__SENDANA_ENDING_SENT) {
        window.__SENDANA_ENDING_SENT = true;
        if (nextWrap) nextWrap.style.display = 'none';
        try { video.pause(); } catch (_) {}
        fetch('http://127.0.0.1:__SENDANA_PORT__/internal/song-ended', { method: 'POST' }).catch(() => {});
      }
    } else if (timeLeft > 5) {
      window.__SENDANA_ENDING_SENT = false;
    }
  }

  function boot() {
    injectStyle();
    injectHud();
    skipAds();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  }
  boot();
  setInterval(skipAds, 150);
  setInterval(() => {
    injectStyle();
    injectHud();
    checkProgress();
  }, 800);
})();
"#;

/// Script injected into the Controller's m.youtube.com browse webview.
/// Completely disables all media playback and intercepts any video/Shorts click to add to queue.
const CONTROLLER_BROWSE_INIT_SCRIPT: &str = r#"
(function () {
  // Hard kill-switch: no video or audio can ever play inside Controller
  try {
    HTMLMediaElement.prototype.play = function () {
      try { this.muted = true; this.pause(); } catch (_) {}
      return Promise.resolve();
    };
  } catch (_) {}

  function injectStyle() {
    if (document.getElementById('sendana-browse-style')) return;
    const host = document.head || document.documentElement;
    if (!host) return;
    const style = document.createElement('style');
    style.id = 'sendana-browse-style';
    style.textContent = `
      ytm-mobile-video-player-renderer, #player-container-id, video, audio { display: none !important; pointer-events: none !important; }
      ytm-promoted-sparkles-web-renderer, ytm-companion-ad-renderer, ad-slot-renderer,
      ytm-promoted-video-renderer, ytm-statement-banner-renderer { display: none !important; }
      body { background-color: #0a0a0a !important; color: #aaa !important; }
    `;
    host.appendChild(style);
  }

  function muteAll() {
    document.querySelectorAll('video, audio').forEach((el) => {
      el.muted = true;
      el.pause();
      el.removeAttribute('src');
    });
  }

  function extractVideoId(href) {
    try {
      const url = new URL(href, location.origin);
      if (url.pathname === '/watch' && url.searchParams.get('v')) {
        return url.searchParams.get('v');
      }
      const m = url.pathname.match(/^\/shorts\/([a-zA-Z0-9_-]{6,})/);
      if (m) return m[1];
    } catch (_) {}
    return null;
  }

  document.addEventListener('click', function (e) {
    const link = e.target && e.target.closest ? e.target.closest('a') : null;
    if (!link || !link.href) return;
    const v = extractVideoId(link.href);
    if (v) {
      e.preventDefault();
      e.stopPropagation();
      e.stopImmediatePropagation();
      fetch('http://127.0.0.1:__SENDANA_PORT__/internal/add-song', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id: v, title: 'Mengambil info...' })
      }).catch(() => {});
    }
  }, true);

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', injectStyle);
  }
  injectStyle();
  setInterval(() => {
    injectStyle();
    muteAll();
  }, 800);
})();
"#;
