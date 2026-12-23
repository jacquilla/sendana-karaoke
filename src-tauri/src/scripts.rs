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

  const API_BASE = 'http://127.0.0.1:__SENDANA_PORT__';
  window.__SENDANA_VOL = typeof window.__SENDANA_VOL === 'number' ? window.__SENDANA_VOL : 1.0;
  window.__SENDANA_NEXT_SONG = window.__SENDANA_NEXT_SONG || '';
  window.__SENDANA_ENDING_SENT = false;
  window.__SENDANA_STATE = {
    venue_name: '',
    has_venue_logo: true,
    next_banner_secs: 90,
    end_trigger_secs: 5,
    media_version: 1
  };
  let lastMutedByAd = false;
  let stateFetching = false;
  let lastLogoSrc = '';

  function sendSongEnded() {
    if (window.__SENDANA_ENDING_SENT) return;
    window.__SENDANA_ENDING_SENT = true;
    const nextWrap = document.getElementById('sendana-next-wrapper');
    if (nextWrap) nextWrap.style.display = 'none';
    const video = document.querySelector('video.html5-main-video, video');
    if (video) {
      try { video.pause(); } catch (_) {}
    }
    fetch(API_BASE + '/internal/song-ended', { method: 'POST' }).catch(() => {});
  }

  function syncPlayerState() {
    if (stateFetching) return;
    stateFetching = true;
    fetch(API_BASE + '/api/player-state', { cache: 'no-store' })
      .then((res) => (res.ok ? res.json() : null))
      .then((data) => {
        if (!data) return;
        if (typeof data.volume === 'number') {
          window.__SENDANA_VOL = Math.max(0, Math.min(1, data.volume / 100));
        }
        window.__SENDANA_NEXT_SONG = typeof data.next_song === 'string' ? data.next_song : '';
        window.__SENDANA_STATE = {
          venue_name: typeof data.venue_name === 'string' ? data.venue_name : '',
          has_venue_logo: data.has_venue_logo !== false,
          next_banner_secs: typeof data.next_banner_secs === 'number' ? data.next_banner_secs : 90,
          end_trigger_secs: typeof data.end_trigger_secs === 'number' ? data.end_trigger_secs : 5,
          media_version: typeof data.media_version === 'number' ? data.media_version : 1
        };
        updateHudBranding();
      })
      .catch(() => {})
      .finally(() => { stateFetching = false; });
  }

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
      .ytp-ce-element, .ytp-ce-covering-overlay, .ytp-cards-teaser, .ytp-watermark,
      .ytp-chrome-top, .ytp-gradient-top, .ytp-pause-overlay, .ytp-endscreen-content { display: none !important; }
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

  function updateHudBranding() {
    const logoWrap = document.getElementById('sendana-tv-logo');
    if (!logoWrap) return;
    const img = logoWrap.querySelector('img');
    const span = logoWrap.querySelector('span');
    const st = window.__SENDANA_STATE;

    if (img) {
      if (st.has_venue_logo) {
        const nextSrc = API_BASE + '/media/venue-logo?v=' + st.media_version;
        if (lastLogoSrc !== nextSrc) {
          lastLogoSrc = nextSrc;
          img.src = nextSrc;
        }
        img.style.display = '';
      } else {
        img.style.display = 'none';
      }
    }
    if (span) {
      const name = (st.venue_name || '').trim();
      span.textContent = name;
      span.style.display = name ? '' : 'none';
    }
    logoWrap.style.display = (st.has_venue_logo || (st.venue_name || '').trim()) ? 'flex' : 'none';
  }

  function injectHud() {
    if (!document.body) return;
    if (!document.getElementById('sendana-tv-logo')) {
      const logo = document.createElement('div');
      logo.id = 'sendana-tv-logo';
      const img = document.createElement('img');
      img.alt = 'Logo';
      img.addEventListener('error', () => { img.style.display = 'none'; });
      const span = document.createElement('span');
      logo.appendChild(img);
      logo.appendChild(span);
      document.body.appendChild(logo);
      updateHudBranding();
    }
    if (!document.getElementById('sendana-next-wrapper')) {
      const wrap = document.createElement('div');
      wrap.id = 'sendana-next-wrapper';
      const label = document.createElement('div');
      label.id = 'sendana-next-label';
      label.textContent = 'NEXT:';
      const text = document.createElement('div');
      text.id = 'sendana-next-text';
      wrap.appendChild(label);
      wrap.appendChild(text);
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
    const st = window.__SENDANA_STATE;

    if (video && !video.__sendanaEndedBound) {
      video.__sendanaEndedBound = true;
      video.addEventListener('ended', () => {
        const adNow = document.querySelector('.ad-showing, .ad-interrupting') !== null;
        if (!adNow) sendSongEnded();
      });
    }

    if (!video || isAd || !Number.isFinite(video.duration) || video.duration <= 0) {
      if (nextWrap) nextWrap.style.display = 'none';
      return;
    }

    const timeLeft = video.duration - video.currentTime;
    const nextBannerSecs = st.next_banner_secs;
    const endTriggerSecs = Math.max(1, st.end_trigger_secs);

    if (nextBannerSecs > 0 && timeLeft <= nextBannerSecs && window.__SENDANA_NEXT_SONG) {
      if (nextText && nextText.textContent !== window.__SENDANA_NEXT_SONG) {
        nextText.textContent = window.__SENDANA_NEXT_SONG;
      }
      if (nextWrap) nextWrap.style.display = 'flex';
    } else if (nextWrap) {
      nextWrap.style.display = 'none';
    }

    if (video.ended || (timeLeft <= endTriggerSecs && timeLeft >= 0)) {
      sendSongEnded();
    } else if (timeLeft > endTriggerSecs) {
      window.__SENDANA_ENDING_SENT = false;
    }
  }

  function boot() {
    injectStyle();
    injectHud();
    syncPlayerState();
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
  setInterval(syncPlayerState, 2000);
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
