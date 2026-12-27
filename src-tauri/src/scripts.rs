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
  window.__SENDANA_PITCH = typeof window.__SENDANA_PITCH === 'number' ? window.__SENDANA_PITCH : 0;
  window.__SENDANA_NEXT_SONG = window.__SENDANA_NEXT_SONG || '';
  window.__SENDANA_ENDING_SENT = false;
  window.__SENDANA_STATE = {
    venue_name: '',
    has_venue_logo: true,
    venue_logo_size: 42,
    next_banner_secs: 90,
    end_trigger_secs: 5,
    media_version: 1
  };
  let lastMutedByAd = false;
  let stateFetching = false;
  let lastLogoSrc = '';
  let lastMeasuredNextSong = '';
  let lastAdCurrentTime = -1;
  let adStallTicks = 0;

  // 0. Strip ad metadata before YouTube schedules pre-roll / mid-roll / SSAI ad breaks.
  // WHY: Blocking ad URLs at network level alone leaves the player stuck inside an empty ad slot;
  // pruning JSON.parse, Response.prototype.json, and ytInitialPlayerResponse stops ad scheduling at source.
  const AD_RESPONSE_KEYS = [
    'adPlacements',
    'playerAds',
    'adSlots',
    'adBreakHeartbeatParams',
    'adBreakParams'
  ];
  function pruneAdKeys(target) {
    if (!target || typeof target !== 'object') return;
    for (let i = 0; i < AD_RESPONSE_KEYS.length; i++) {
      const k = AD_RESPONSE_KEYS[i];
      if (Object.prototype.hasOwnProperty.call(target, k)) {
        try {
          if (Array.isArray(target[k])) target[k] = [];
          else delete target[k];
        } catch (_) {}
      }
    }
  }
  function stripAdMetadata(obj) {
    if (!obj || typeof obj !== 'object') return obj;
    pruneAdKeys(obj);
    if (obj.playerResponse && typeof obj.playerResponse === 'object') {
      pruneAdKeys(obj.playerResponse);
    }
    return obj;
  }
  if (!window.__SENDANA_JSON_HOOKED) {
    window.__SENDANA_JSON_HOOKED = true;
    try {
      const origParse = JSON.parse;
      JSON.parse = function () {
        const res = origParse.apply(this, arguments);
        return stripAdMetadata(res);
      };
    } catch (_) {}
    try {
      if (typeof Response !== 'undefined' && Response.prototype && Response.prototype.json) {
        const origRespJson = Response.prototype.json;
        Response.prototype.json = function () {
          return origRespJson.apply(this, arguments).then((data) => stripAdMetadata(data));
        };
      }
    } catch (_) {}
    try {
      let ytPlayerResp = window.ytInitialPlayerResponse;
      if (ytPlayerResp) stripAdMetadata(ytPlayerResp);
      Object.defineProperty(window, 'ytInitialPlayerResponse', {
        configurable: true,
        get() { return ytPlayerResp; },
        set(val) { ytPlayerResp = stripAdMetadata(val); }
      });
    } catch (_) {}
  }

  // Real-time Web Audio API Pitch Shifter (dual-delay Jungle algorithm, no speed change)
  let pitchEngine = null;

  function createFadeBuffer(ctx, activeTime, fadeTime) {
    const len1 = Math.floor(activeTime * ctx.sampleRate);
    const len2 = Math.floor((activeTime - 2 * fadeTime) * ctx.sampleRate);
    const len = len1 + len2;
    const buf = ctx.createBuffer(1, len, ctx.sampleRate);
    const p = buf.getChannelData(0);
    const fadeLen = Math.floor(fadeTime * ctx.sampleRate);
    const fadeIdx1 = fadeLen;
    const fadeIdx2 = len1 - fadeLen;
    for (let i = 0; i < len1; ++i) {
      if (i < fadeIdx1) p[i] = Math.sqrt(i / fadeLen);
      else if (i >= fadeIdx2) p[i] = Math.sqrt(1 - (i - fadeIdx2) / fadeLen);
      else p[i] = 1;
    }
    for (let i = len1; i < len; ++i) p[i] = 0;
    return buf;
  }

  function createDelayTimeBuffer(ctx, activeTime, fadeTime, shiftUp) {
    const len1 = Math.floor(activeTime * ctx.sampleRate);
    const len2 = Math.floor((activeTime - 2 * fadeTime) * ctx.sampleRate);
    const len = len1 + len2;
    const buf = ctx.createBuffer(1, len, ctx.sampleRate);
    const p = buf.getChannelData(0);
    for (let i = 0; i < len1; ++i) {
      p[i] = shiftUp ? (len1 - i) / len : i / len1;
    }
    for (let i = len1; i < len; ++i) p[i] = 0;
    return buf;
  }

  function ensurePitchEngine(video) {
    if (!video) return null;
    if (pitchEngine && pitchEngine.video === video) {
      if (pitchEngine.ctx.state === 'suspended') {
        pitchEngine.ctx.resume().catch(() => {});
      }
      return pitchEngine;
    }
    try {
      const AudioCtx = window.AudioContext || window.webkitAudioContext;
      if (!AudioCtx) return null;
      const ctx = new AudioCtx();
      const source = ctx.createMediaElementSource(video);
      const dryGain = ctx.createGain();
      const wetGain = ctx.createGain();
      dryGain.gain.value = 1;
      wetGain.gain.value = 0;

      const delayTime = 0.1;
      const fadeTime = 0.05;
      const bufferTime = 0.1;

      const mod1 = ctx.createBufferSource();
      const mod2 = ctx.createBufferSource();
      const mod3 = ctx.createBufferSource();
      const mod4 = ctx.createBufferSource();
      const shiftDownBuf = createDelayTimeBuffer(ctx, bufferTime, fadeTime, false);
      const shiftUpBuf = createDelayTimeBuffer(ctx, bufferTime, fadeTime, true);
      mod1.buffer = shiftDownBuf; mod2.buffer = shiftDownBuf;
      mod3.buffer = shiftUpBuf; mod4.buffer = shiftUpBuf;
      mod1.loop = mod2.loop = mod3.loop = mod4.loop = true;

      const mod1Gain = ctx.createGain();
      const mod2Gain = ctx.createGain();
      const mod3Gain = ctx.createGain();
      const mod4Gain = ctx.createGain();
      const modGain1 = ctx.createGain();
      const modGain2 = ctx.createGain();
      const delay1 = ctx.createDelay(1.0);
      const delay2 = ctx.createDelay(1.0);

      mod1.connect(mod1Gain); mod2.connect(mod2Gain);
      mod3.connect(mod3Gain); mod4.connect(mod4Gain);
      mod1Gain.connect(modGain1); mod2Gain.connect(modGain2);
      mod3Gain.connect(modGain1); mod4Gain.connect(modGain2);
      modGain1.connect(delay1.delayTime);
      modGain2.connect(delay2.delayTime);

      const fade1 = ctx.createBufferSource();
      const fade2 = ctx.createBufferSource();
      const fadeBuf = createFadeBuffer(ctx, bufferTime, fadeTime);
      fade1.buffer = fadeBuf; fade2.buffer = fadeBuf;
      fade1.loop = fade2.loop = true;

      const mix1 = ctx.createGain();
      const mix2 = ctx.createGain();
      mix1.gain.value = 0;
      mix2.gain.value = 0;
      fade1.connect(mix1.gain);
      fade2.connect(mix2.gain);

      source.connect(dryGain);
      dryGain.connect(ctx.destination);

      source.connect(delay1);
      source.connect(delay2);
      delay1.connect(mix1);
      delay2.connect(mix2);
      mix1.connect(wetGain);
      mix2.connect(wetGain);
      wetGain.connect(ctx.destination);

      const t = ctx.currentTime + 0.05;
      const t2 = t + bufferTime - fadeTime;
      mod1.start(t); mod2.start(t2);
      mod3.start(t); mod4.start(t2);
      fade1.start(t); fade2.start(t2);

      pitchEngine = {
        video, ctx, dryGain, wetGain,
        mod1Gain, mod2Gain, mod3Gain, mod4Gain,
        modGain1, modGain2, delayTime
      };
      return pitchEngine;
    } catch (_) {
      return null;
    }
  }

  window.__SENDANA_SET_PITCH = function (semitones) {
    const st = Math.max(-6, Math.min(6, Math.round(Number(semitones) || 0)));
    window.__SENDANA_PITCH = st;
    if (st === 0 && !pitchEngine) return;
    const video = document.querySelector('video.html5-main-video, video');
    const eng = ensurePitchEngine(video);
    if (!eng) return;
    const now = eng.ctx.currentTime;
    if (st === 0) {
      eng.dryGain.gain.setTargetAtTime(1, now, 0.02);
      eng.wetGain.gain.setTargetAtTime(0, now, 0.02);
      return;
    }
    eng.dryGain.gain.setTargetAtTime(0, now, 0.02);
    eng.wetGain.gain.setTargetAtTime(1, now, 0.02);
    const ratio = Math.pow(2, st / 12);
    const offset = ratio - 1;
    if (offset > 0) {
      eng.mod1Gain.gain.value = 0;
      eng.mod2Gain.gain.value = 0;
      eng.mod3Gain.gain.value = 1;
      eng.mod4Gain.gain.value = 1;
      eng.modGain1.gain.value = 0.5 * eng.delayTime * offset;
      eng.modGain2.gain.value = 0.5 * eng.delayTime * offset;
    } else {
      eng.mod1Gain.gain.value = 1;
      eng.mod2Gain.gain.value = 1;
      eng.mod3Gain.gain.value = 0;
      eng.mod4Gain.gain.value = 0;
      eng.modGain1.gain.value = 0.5 * eng.delayTime * (-offset);
      eng.modGain2.gain.value = 0.5 * eng.delayTime * (-offset);
    }
  };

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
        if (typeof data.pitch === 'number') {
          window.__SENDANA_SET_PITCH(data.pitch);
        }
        window.__SENDANA_NEXT_SONG = typeof data.next_song === 'string' ? data.next_song : '';
        window.__SENDANA_STATE = {
          venue_name: typeof data.venue_name === 'string' ? data.venue_name : '',
          has_venue_logo: data.has_venue_logo !== false,
          venue_logo_size: typeof data.venue_logo_size === 'number' ? data.venue_logo_size : 42,
          next_banner_secs: typeof data.next_banner_secs === 'number' ? data.next_banner_secs : 90,
          end_trigger_secs: typeof data.end_trigger_secs === 'number' ? data.end_trigger_secs : 5,
          media_version: typeof data.media_version === 'number' ? data.media_version : 1,
          visual: data.visual || null
        };
        updateHudBranding();
        updateVideotronOverlay();
      })
      .catch(() => {})
      .finally(() => { stateFetching = false; });
  }

  // 1. Fullscreen Karaoke CSS + HUD + Videotron styles
  function injectStyle() {
    const host = document.head || document.documentElement;
    if (!host) return;
    if (!document.getElementById('sendana-fonts-link')) {
      const link = document.createElement('link');
      link.id = 'sendana-fonts-link';
      link.rel = 'stylesheet';
      link.href = API_BASE + '/fonts/fonts.css';
      host.appendChild(link);
    }
    if (document.getElementById('sendana-karaoke-style')) return;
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
        position: fixed; top: 24px; right: 32px; z-index: 2147483645;
        display: flex; align-items: center; gap: 10px; pointer-events: none;
        font-family: 'Segoe UI', Roboto, Arial, sans-serif;
        color: #fff; text-shadow: 2px 2px 4px rgba(0,0,0,0.9);
        font-weight: 800; font-size: 20px; letter-spacing: 2px; opacity: 0.9;
      }
      #sendana-tv-logo img { height: 42px; width: auto; filter: drop-shadow(0 0 8px rgba(134,220,61,0.6)); }

      #sendana-next-wrapper {
        position: fixed; top: 24px; left: 0; z-index: 2147483646;
        display: none; align-items: center; gap: 18px;
        min-width: 24vw; max-width: 50vw; box-sizing: border-box;
        background: linear-gradient(90deg, rgba(10,10,16,0.95), rgba(28,8,20,0.93));
        backdrop-filter: blur(8px); -webkit-backdrop-filter: blur(8px);
        border-top: 1px solid rgba(255,255,255,0.16);
        border-bottom: 1px solid rgba(255,255,255,0.16);
        border-right: 5px solid #f21375; border-radius: 0 14px 14px 0;
        padding: 20px 32px; box-shadow: 0 8px 32px rgba(0,0,0,0.8);
        pointer-events: none; overflow: hidden;
        font-family: 'Segoe UI', Roboto, Arial, sans-serif;
      }
      #sendana-next-label {
        color: #f21375; font-weight: 900; font-size: clamp(24px, 2.1vw, 40px);
        letter-spacing: 2px; line-height: 1.1; white-space: nowrap; flex-shrink: 0;
        text-shadow: 0 0 12px rgba(242,19,117,0.65), 0 2px 6px rgba(0,0,0,0.95);
        padding-right: 18px; border-right: 1px solid rgba(255,255,255,0.22);
      }
      #sendana-next-viewport {
        flex: 1 1 auto; min-width: 0; overflow: hidden; white-space: nowrap;
        -webkit-mask-image: linear-gradient(90deg, transparent 0%, #000 28px, #000 calc(100% - 28px), transparent 100%);
        mask-image: linear-gradient(90deg, transparent 0%, #000 28px, #000 calc(100% - 28px), transparent 100%);
      }
      #sendana-next-track {
        display: inline-flex; align-items: center; will-change: transform;
        animation: sendanaNextScroll var(--sendana-next-dur, 8s) linear infinite;
      }
      .sendana-next-item {
        display: inline-block; flex-shrink: 0; white-space: pre;
        color: #fff; font-weight: 800; font-size: clamp(26px, 2.5vw, 48px);
        letter-spacing: 0.5px; line-height: 1.15;
        text-shadow: 0 2px 6px rgba(0,0,0,0.95), 0 0 2px rgba(0,0,0,0.95);
      }
      @keyframes sendanaNextScroll {
        0% { transform: translate3d(0,0,0); }
        100% { transform: translate3d(-50%,0,0); }
      }

      #sendana-vt-layer {
        position: fixed; left: 0; right: 0; z-index: 2147483647;
        pointer-events: none; display: none; overflow: hidden; padding: 18px 0;
      }
      #sendana-vt-layer.pos-top { top: 32px; bottom: auto; transform: none; }
      #sendana-vt-layer.pos-center, #sendana-vt-layer.mode-static { top: 50%; bottom: auto; transform: translateY(-50%); }
      #sendana-vt-layer.pos-bottom { top: auto; bottom: 48px; transform: none; }
      #sendana-vt-mq { display: none; width: 100%; overflow: hidden; white-space: nowrap; }
      #sendana-vt-mq-track {
        display: inline-block; padding-left: 100vw; will-change: transform;
        animation: sendanaVtScroll var(--svt-dur, 14s) linear infinite;
      }
      @keyframes sendanaVtScroll { 0% { transform: translate3d(0,0,0); } 100% { transform: translate3d(-100%,0,0); } }
      #sendana-vt-static {
        display: none; width: 100%; max-width: 90vw; margin: 0 auto; text-align: center;
        padding: 0 3vw; box-sizing: border-box; overflow-wrap: break-word; word-wrap: break-word;
        text-wrap: balance; -webkit-line-clamp: 5; -webkit-box-orient: vertical; overflow: hidden;
      }
      .svt-text {
        font-family: var(--svt-font, 'Orbitron'), sans-serif;
        font-size: var(--svt-size, 72px); font-weight: 800; letter-spacing: 3px;
        line-height: 1.15; color: #fff; text-transform: uppercase;
      }
      .svt-effect-neon {
        color: #fff;
        text-shadow: 0 0 8px #fff, 0 0 18px var(--svt-color, #f21375), 0 0 36px var(--svt-color, #f21375), 0 0 64px var(--svt-color, #f21375);
      }
      .svt-effect-rgb {
        background: linear-gradient(90deg, #ff007f, #ffae00, #00ff88, #00d4ff, #9d4edd, #ff007f);
        background-size: 200% auto; -webkit-background-clip: text; background-clip: text;
        color: transparent; filter: drop-shadow(0 0 14px rgba(255,255,255,0.35));
        animation: sendanaVtRgb 3s linear infinite;
      }
      @keyframes sendanaVtRgb { 0% { background-position: 0% center; } 100% { background-position: 200% center; } }
      .svt-effect-pulse {
        color: #fff;
        text-shadow: 0 0 12px var(--svt-color, #f21375), 0 0 32px var(--svt-color, #f21375), 0 4px 16px rgba(0,0,0,0.9);
        animation: sendanaVtPulse 0.65s ease-in-out infinite alternate;
      }
      @keyframes sendanaVtPulse { 0% { opacity: 0.72; transform: scale(0.97); } 100% { opacity: 1; transform: scale(1.03); } }
      .svt-effect-clean {
        color: var(--svt-color, #fff);
        text-shadow: 0 4px 18px rgba(0,0,0,0.95), 0 0 6px rgba(0,0,0,0.9);
      }
    `;
    host.appendChild(style);
  }

  function isTopTvTextActive() {
    const v = window.__SENDANA_STATE && window.__SENDANA_STATE.visual;
    if (!v) return false;
    const mode = v.textMode || 'off';
    const txt = typeof v.text === 'string' ? v.text.trim() : '';
    const pos = v.textPosition || 'bottom';
    return mode === 'marquee' && pos === 'top' && txt.length > 0;
  }

  // WHY: Size the marquee viewport to 1x title width (not 2x duplicated track) so the flexible
  // 24vw..50vw box fits short titles cleanly, while repeating units when needed to fill min-width.
  function updateNextMarquee(title) {
    const viewport = document.getElementById('sendana-next-viewport');
    const track = document.getElementById('sendana-next-track');
    const itemA = document.getElementById('sendana-next-item-a');
    const itemB = document.getElementById('sendana-next-item-b');
    if (!viewport || !track || !itemA || !itemB) return;

    const clean = (title || '').trim();
    if (!clean || lastMeasuredNextSong === clean) return;

    const unit = clean + '   •   ';
    itemA.textContent = unit;
    itemB.textContent = unit;

    const unitWidth = itemA.getBoundingClientRect().width;
    if (unitWidth <= 0) return;

    viewport.style.width = Math.ceil(unitWidth) + 'px';
    const vpWidth = viewport.getBoundingClientRect().width;
    const copiesPerHalf = Math.max(1, Math.ceil(vpWidth / unitWidth));
    const halfText = unit.repeat(copiesPerHalf);
    itemA.textContent = halfText;
    itemB.textContent = halfText;

    const halfWidth = unitWidth * copiesPerHalf;
    const durSecs = Math.max(4, halfWidth / 100);
    track.style.setProperty('--sendana-next-dur', durSecs.toFixed(2) + 's');
    lastMeasuredNextSong = clean;
  }

  function updateVideotronOverlay() {
    const layer = document.getElementById('sendana-vt-layer');
    const mq = document.getElementById('sendana-vt-mq');
    const mqTrack = document.getElementById('sendana-vt-mq-track');
    const stEl = document.getElementById('sendana-vt-static');
    if (!layer || !mq || !mqTrack || !stEl) return;
    const v = window.__SENDANA_STATE.visual;
    const txt = v && typeof v.text === 'string' ? v.text.trim() : '';
    const mode = v && v.textMode ? v.textMode : 'off';
    if (!v || mode === 'off' || !txt) {
      layer.style.display = 'none';
      checkProgress();
      return;
    }
    layer.style.display = 'block';
    const root = document.documentElement;
    root.style.setProperty('--svt-font', '"' + (v.textFont || 'Orbitron') + '"');
    root.style.setProperty('--svt-color', v.textColor || '#f21375');
    const speed = Math.max(1, Math.min(10, Number(v.marqueeSpeed) || 5));
    root.style.setProperty('--svt-dur', Math.max(4, 24 - speed * 2) + 's');
    const effClass = 'svt-text svt-effect-' + (v.textEffect || 'neon');

    if (mode === 'marquee') {
      layer.className = 'pos-' + (v.textPosition || 'bottom');
      root.style.setProperty('--svt-size', (v.textSize || 72) + 'px');
      stEl.style.display = 'none';
      mq.style.display = 'block';
      mqTrack.className = effClass;
      if (mqTrack.textContent !== txt) mqTrack.textContent = txt;
    } else {
      layer.className = 'mode-static';
      const len = txt.length;
      let autoSize = 'clamp(28px, 3.8vw, 56px)';
      if (len <= 12) autoSize = 'clamp(64px, 11vw, 150px)';
      else if (len <= 28) autoSize = 'clamp(52px, 8.5vw, 120px)';
      else if (len <= 60) autoSize = 'clamp(42px, 6.5vw, 92px)';
      else if (len <= 110) autoSize = 'clamp(34px, 5vw, 72px)';
      root.style.setProperty('--svt-size', autoSize);
      mq.style.display = 'none';
      stEl.style.display = '-webkit-box';
      stEl.className = effClass;
      stEl.textContent = txt;
    }
    checkProgress();
  }
  window.__SENDANA_APPLY_VISUAL = updateVideotronOverlay;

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
        const logoSize = Math.max(16, Math.min(160, Number(st.venue_logo_size) || 42));
        img.style.height = logoSize + 'px';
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
      const viewport = document.createElement('div');
      viewport.id = 'sendana-next-viewport';
      const track = document.createElement('div');
      track.id = 'sendana-next-track';
      const itemA = document.createElement('span');
      itemA.id = 'sendana-next-item-a';
      itemA.className = 'sendana-next-item';
      const itemB = document.createElement('span');
      itemB.id = 'sendana-next-item-b';
      itemB.className = 'sendana-next-item';
      itemB.setAttribute('aria-hidden', 'true');
      track.appendChild(itemA);
      track.appendChild(itemB);
      viewport.appendChild(track);
      wrap.appendChild(label);
      wrap.appendChild(viewport);
      document.body.appendChild(wrap);
      lastMeasuredNextSong = '';
    }
    if (!document.getElementById('sendana-vt-layer')) {
      const layer = document.createElement('div');
      layer.id = 'sendana-vt-layer';
      const mq = document.createElement('div');
      mq.id = 'sendana-vt-mq';
      const mqTrack = document.createElement('span');
      mqTrack.id = 'sendana-vt-mq-track';
      mq.appendChild(mqTrack);
      const stEl = document.createElement('div');
      stEl.id = 'sendana-vt-static';
      layer.appendChild(mq);
      layer.appendChild(stEl);
      document.body.appendChild(layer);
      updateVideotronOverlay();
    }
  }

  // 2. Seek-based Ad Skipper with anti-freeze stall fallback
  function skipAds() {
    const player = document.querySelector('#movie_player, .html5-video-player');
    const video = document.querySelector('video.html5-main-video, video');
    const hasAdOverlay = !!document.querySelector(
      '.ytp-ad-player-overlay, .ytp-ad-player-overlay-layout, .ytp-ad-preview-container, .ytp-ad-text'
    );
    const isAd = !!(
      (player && (player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting'))) ||
      document.querySelector('.ad-showing, .ad-interrupting') ||
      hasAdOverlay
    );

    // Click any visible skip button immediately
    const skipSelectors = [
      '.ytp-skip-ad-button',
      '.ytp-ad-skip-button',
      '.ytp-ad-skip-button-modern',
      '.ytp-ad-skip-button-slot button',
      'button[class*="skip-ad"]',
      'button.ytp-ad-overlay-close-button'
    ];
    for (const sel of skipSelectors) {
      const btn = document.querySelector(sel);
      if (btn && btn.offsetParent !== null) {
        try { btn.click(); } catch (_) {}
      }
    }

    // Dismiss YouTube anti-adblock enforcement dialogs if they appear
    const enforcement = document.querySelector('ytd-enforcement-message-view-model');
    if (enforcement) {
      const dialog = enforcement.closest('tp-yt-paper-dialog');
      try { if (dialog) dialog.remove(); else enforcement.remove(); } catch (_) {}
      if (video && video.paused) {
        try { video.play().catch(() => {}); } catch (_) {}
      }
    }

    if (isAd && video) {
      if (!video.muted) {
        video.muted = true;
        lastMutedByAd = true;
      }
      if (Math.abs(video.currentTime - lastAdCurrentTime) < 0.05) {
        adStallTicks += 1;
      } else {
        adStallTicks = 0;
        lastAdCurrentTime = video.currentTime;
      }
      // WHY: Spamming currentTime = duration on unskippable/SSAI mid-rolls can freeze WebView2
      // buffering until the ad timer naturally expires; fall back to 16x play() when stalled.
      if (adStallTicks < 3 && Number.isFinite(video.duration) && video.duration > 0) {
        if (video.currentTime < video.duration - 0.1) {
          try { video.currentTime = video.duration; } catch (_) {}
        }
      } else {
        try { video.playbackRate = 16; } catch (_) {}
        if (video.paused) {
          try { video.play().catch(() => {}); } catch (_) {}
        }
      }
    } else if (!isAd && video) {
      lastAdCurrentTime = -1;
      adStallTicks = 0;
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

    const shouldShowNext =
      nextBannerSecs > 0 &&
      timeLeft <= nextBannerSecs &&
      !!window.__SENDANA_NEXT_SONG &&
      !isTopTvTextActive();

    if (shouldShowNext) {
      if (nextWrap) {
        nextWrap.style.display = 'flex';
        updateNextMarquee(window.__SENDANA_NEXT_SONG);
      }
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
    try {
      if (window.ytInitialPlayerResponse) {
        stripAdMetadata(window.ytInitialPlayerResponse);
      }
    } catch (_) {}
    injectStyle();
    injectHud();
    syncPlayerState();
    skipAds();
  }

  window.addEventListener('resize', () => {
    lastMeasuredNextSong = '';
    const nextWrap = document.getElementById('sendana-next-wrapper');
    if (nextWrap && nextWrap.style.display !== 'none' && window.__SENDANA_NEXT_SONG) {
      updateNextMarquee(window.__SENDANA_NEXT_SONG);
    }
  });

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_script_replaces_port_and_includes_midroll_ad_defenses() {
        let script = player_yt_init_script(3456);
        assert!(script.contains("http://127.0.0.1:3456"));
        assert!(!script.contains("__SENDANA_PORT__"));
        assert!(script.contains("adPlacements"));
        assert!(script.contains("playerAds"));
        assert!(script.contains("adSlots"));
        assert!(script.contains("adBreakHeartbeatParams"));
        assert!(script.contains("adBreakParams"));
        assert!(script.contains("Response.prototype.json"));
        assert!(script.contains("Object.defineProperty(window, 'ytInitialPlayerResponse'"));
        assert!(script.contains("ytd-enforcement-message-view-model"));
        assert!(script.contains("window.ytInitialPlayerResponse"));
        assert!(script.contains("adStallTicks"));
        assert!(script.contains("video.playbackRate = 16"));
    }

    #[test]
    fn controller_browse_script_replaces_port() {
        let script = controller_browse_init_script(3456);
        assert!(script.contains("http://127.0.0.1:3456/internal/add-song"));
        assert!(!script.contains("__SENDANA_PORT__"));
    }

    #[test]
    fn next_banner_layout_is_top_left_half_screen_and_2x_responsive() {
        let js = player_yt_init_script(3000);
        // Positive contracts: top-left docked, flexible 24vw..50vw, 2x responsive clamp, high contrast
        assert!(js.contains("position: fixed; top: 24px; left: 0;"));
        assert!(js.contains("min-width: 24vw; max-width: 50vw;"));
        assert!(js.contains("border-right: 5px solid #f21375;"));
        assert!(js.contains("backdrop-filter: blur(8px);"));
        assert!(js.contains("font-size: clamp(24px, 2.1vw, 40px);"));
        assert!(js.contains("font-size: clamp(26px, 2.5vw, 48px);"));
        assert!(js.contains("border-right: 1px solid rgba(255,255,255,0.22);"));

        // Negative contracts: old bottom-right static ellipsis layout must not remain
        assert!(!js.contains("bottom: 36px; right: 0;"));
        assert!(!js.contains("max-width: 70vw;"));
        assert!(!js.contains("text-overflow: ellipsis;"));
    }

    #[test]
    fn next_banner_marquee_is_seamless_loop_with_fade_and_constant_speed() {
        let js = player_yt_init_script(3000);
        assert!(js.contains("#sendana-next-viewport"));
        assert!(js.contains("#sendana-next-track"));
        assert!(js.contains("sendanaNextScroll"));
        assert!(js.contains("translate3d(-50%,0,0)"));
        assert!(js.contains("mask-image: linear-gradient(90deg, transparent 0%, #000 28px, #000 calc(100% - 28px), transparent 100%)"));
        assert!(js.contains("--sendana-next-dur"));
        assert!(js.contains("'   •   '"));
        assert!(js.contains("addEventListener('resize'"));
    }

    #[test]
    fn next_banner_hides_when_top_tv_text_is_active() {
        let js = player_yt_init_script(3000);
        assert!(js.contains("function isTopTvTextActive()"));
        assert!(js.contains("mode === 'marquee' && pos === 'top' && txt.length > 0"));
        assert!(js.contains("!isTopTvTextActive()"));
        assert!(js.contains("window.__SENDANA_APPLY_VISUAL = updateVideotronOverlay;"));
    }
}
