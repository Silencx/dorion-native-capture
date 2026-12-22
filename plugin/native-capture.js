// native-capture.js - Dorion plugin
//
// Replaces Go Live's screen capture with frames from dorion-capture.exe (Windows Graphics
// Capture), which keeps working while a game is in front. If the helper is not running, the
// plugin starts it by opening its link type (dorion-capture:, registered by the exe's setup);
// Dorion's normal capture stays available if it can't be started.
//
// Frames are received and decoded into VideoFrames on a Web Worker, so Discord's busy main
// thread never delays them, and are written straight into a video track (one frame in, one
// frame out). A canvas is used only if that track type is unavailable.
//
// This file is the Dorion plugin as it is. build-shelter.mjs turns it into a shelter plugin,
// which starts the same function with its own `host`:
//   shelter      true when loaded by shelter
//   store        shelter's saved data for this plugin ({ ready, asked })
//   exe          { url } to download dorion-capture.exe from, or null
// Returns { stop, settings }: stop undoes everything (shelter plugins can be switched off),
// settings builds the settings page shelter shows.
((host) => {
  // Installed both in Dorion and in shelter: shelter's is used, because only that one updates
  // itself. Dorion's loads first, so shelter's takes over from it.
  const other = window.__nativeCapture;
  if (other && (!host.shelter || other.shelter)) {
    console.warn('[native-capture] already loaded (installed both in Dorion and in shelter?)');
    return { stop() {}, settings: () => document.createTextNode('Already loaded.') };
  }

  const HELPER_URL = 'ws://127.0.0.1:47823';
  const HELPER_LINK = 'dorion-capture://start';
  const md = navigator.mediaDevices;
  const ownGetDisplayMedia = Object.getOwnPropertyDescriptor(md, 'getDisplayMedia'); // normally inherited
  // Dorion's normal capture, not the other copy's list. Copies from before `original` was kept
  // leave only the browser's own: ask that to leave out Dorion's sound, as Dorion does.
  const originalGetDisplayMedia = !other ? md.getDisplayMedia.bind(md) : other.original ?? ((options = {}) => {
    const audio = options.audio && { ...(typeof options.audio === 'object' ? options.audio : {}), restrictOwnAudio: true };
    return MediaDevices.prototype.getDisplayMedia.call(md, { ...options, audio });
  });
  window.__nativeCapture = { shelter: host.shelter, original: originalGetDisplayMedia };

  // ---- worker: WebSocket + NV12 -> VideoFrame ------------------------------------------
  const workerSource = `
    let ws;
    const colorSpace = { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: false };
    onmessage = (e) => {
      const m = e.data;
      if (m.type === 'open') {
        ws = new WebSocket(m.url);
        ws.binaryType = 'arraybuffer';
        ws.onopen = () => postMessage({ type: 'open' });
        ws.onerror = () => postMessage({ type: 'error' });
        ws.onclose = () => postMessage({ type: 'close' });
        ws.onmessage = (ev) => {
          if (typeof ev.data === 'string') return postMessage({ type: 'json', data: ev.data });
          const buf = ev.data;
          const head = new DataView(buf, 0, 16);
          const w = head.getUint32(0, true);
          const h = head.getUint32(4, true);
          const timestamp = Number(head.getBigUint64(8, true));
          if (w === 0) {
            // Sound: h is the sample rate, then 32-bit float stereo samples.
            const samples = new Float32Array(buf, 16);
            if (!samples.length) return;
            const audio = new AudioData({
              format: 'f32', sampleRate: h, numberOfChannels: 2,
              numberOfFrames: samples.length / 2, timestamp, data: samples,
            });
            return postMessage({ type: 'audio', audio }, [audio]);
          }
          const frame = new VideoFrame(new Uint8Array(buf, 16), {
            format: 'NV12', codedWidth: w, codedHeight: h, timestamp, colorSpace,
          });
          postMessage({ type: 'frame', frame }, [frame]);
        };
      } else if (m.type === 'send') {
        if (ws && ws.readyState === 1) ws.send(m.data);
      } else if (m.type === 'close') {
        if (ws) ws.close();
        close();
      }
    };`;
  const workerUrl = URL.createObjectURL(new Blob([workerSource], { type: 'text/javascript' }));

  /** Connection to the helper, running on a worker. */
  function connect() {
    return new Promise((resolve, reject) => {
      const worker = new Worker(workerUrl);
      const link = {
        onjson: null, onframe: null, onaudio: null, onclose: null, closed: false,
        send: (obj) => worker.postMessage({ type: 'send', data: JSON.stringify(obj) }),
        close: () => {
          if (link.closed) return;
          link.closed = true;
          worker.postMessage({ type: 'close' });
        },
      };
      const timer = setTimeout(() => { link.close(); reject(new Error('timeout')); }, 1500);
      worker.onmessage = (e) => {
        const m = e.data;
        if (m.type === 'open') { clearTimeout(timer); resolve(link); }
        else if (m.type === 'error') { clearTimeout(timer); link.close(); reject(new Error('helper not running')); }
        else if (m.type === 'json') link.onjson?.(JSON.parse(m.data));
        else if (m.type === 'frame') { if (link.onframe) link.onframe(m.frame); else m.frame.close(); }
        else if (m.type === 'audio') { if (link.onaudio) link.onaudio(m.audio); else m.audio.close(); }
        else if (m.type === 'close') { link.closed = true; link.onclose?.(); }
      };
      worker.postMessage({ type: 'open', url: HELPER_URL });
    });
  }

  const num = (v, fallback) => {
    if (typeof v === 'number') return v;
    if (v && typeof v === 'object') return v.exact ?? v.ideal ?? v.max ?? fallback;
    return fallback;
  };

  // ---- Discord's own stream quality settings -------------------------------------------
  // The web version of Discord has no resolution/frame rate menu (only the desktop app builds
  // it), so the picker offers the same choices and writes them into Discord's own stream
  // settings, checked with Discord's own permission rule (Nitro, server boosts). If any of
  // this can't be found (Discord changed), the picker simply shows no quality choice.
  const discord = (() => {
    // Dorion loads Vencord and shelter, which wrap Discord's modules; their own lookup APIs are
    // tried first, then a direct search of Discord's webpack modules.
    const vc = () => window.Vencord?.Webpack;
    const sh = () => window.shelter?.flux;
    let req = null;
    const found = {};
    function wreq() {
      if (req) return req;
      req = vc()?.wreq ?? null;
      if (req) return req;
      try {
        window.webpackChunkdiscord_app?.push([[Symbol('native-capture')], {}, (r) => { req = r; }]);
      } catch { /* not Discord */ }
      return req;
    }
    function* exportsAll() {
      const cache = vc()?.cache ?? wreq()?.c ?? {};
      for (const m of Object.values(cache)) {
        const e = m?.exports;
        if (!e || (typeof e !== 'object' && typeof e !== 'function')) continue;
        yield e;
        for (const k of Object.keys(e)) {
          try { yield e[k]; } catch { /* getter threw */ }
        }
      }
    }
    function store(name) {
      if (found[name]) return found[name];
      try { const s = sh()?.stores?.[name]; if (s) return (found[name] = s); } catch { /* ignore */ }
      try { const s = vc()?.findStore?.(name); if (s) return (found[name] = s); } catch { /* ignore */ }
      for (const e of exportsAll()) {
        try { if (typeof e?.getName === 'function' && e.getName() === name) return (found[name] = e); } catch { /* ignore */ }
      }
      return null;
    }
    function dispatcher() {
      if (found.dispatcher) return found.dispatcher;
      const known = sh()?.dispatcher ?? vc()?.Common?.FluxDispatcher;
      if (known?.dispatch) return (found.dispatcher = known);
      for (const e of exportsAll()) {
        if (e && typeof e.dispatch === 'function' && typeof e.subscribe === 'function' && typeof e.register === 'function') {
          return (found.dispatcher = e);
        }
      }
      return null;
    }
    function canStreamWith() {
      if ('canStream' in found) return found.canStream;
      found.canStream = null;
      try {
        const fn = vc()?.findByCode?.('canStreamWithSettings');
        if (typeof fn === 'function') return (found.canStream = fn);
      } catch { /* not found that way */ }
      const r = wreq();
      for (const id of Object.keys(r?.m || {})) {
        let src = '';
        try { const f = r.m[id]; src = String(f?.$$vencordOriginal ?? f); } catch { continue; }
        if (!src.includes('canStreamWithSettings')) continue;
        try {
          const ex = r(id);
          const fn = Object.values(ex).find((v) => typeof v === 'function');
          if (fn) found.canStream = fn;
        } catch { /* ignore */ }
        break;
      }
      return found.canStream;
    }

    const PRESET_CUSTOM = 3;
    const RESOLUTIONS = [[720, '720p'], [1080, '1080p'], [1440, '1440p'], [0, 'Source']];
    const FPS = [[15, '15 fps'], [30, '30 fps'], [60, '60 fps']];

    /** Choices this account may use here, decided by Discord's own permission check, or null
     *  if Discord's internals weren't found (then no choice is offered). */
    function options() {
      try {
        const can = canStreamWith();
        const users = store('UserStore'), channels = store('ChannelStore'), guilds = store('GuildStore');
        const selected = store('SelectedChannelStore'), settings = store('ApplicationStreamingSettingsStore');
        if (!can || !users || !channels || !guilds || !selected || !settings || !dispatcher()) return null;
        const channel = channels.getChannel(selected.getVoiceChannelId());
        const tier = guilds.getGuild(channel?.guild_id)?.premiumTier;
        const user = users.getCurrentUser();
        const allowed = (res, fps) => {
          try { return !!can(PRESET_CUSTOM, res, fps, user, tier, channel); } catch { return false; }
        };
        const state = settings.getState();
        return { allowed, current: { resolution: state.resolution, fps: state.fps } };
      } catch { return null; }
    }

    /** Store the choice in Discord's stream settings (used when Discord starts the stream). */
    function choose(resolution, fps) {
      try { dispatcher()?.dispatch({ type: 'STREAM_UPDATE_SETTINGS', preset: PRESET_CUSTOM, resolution, frameRate: fps }); } catch { /* ignore */ }
    }

    /** Remember the stream audio choice in Discord's own setting, as its desktop menu does. */
    function chooseSound(on) {
      try { dispatcher()?.dispatch({ type: 'STREAM_UPDATE_SETTINGS', soundshareEnabled: on }); } catch { /* ignore */ }
    }

    /** Once Discord streams our source, make sure the live stream uses the choice, as
     *  Discord's own desktop menu does (same source id: only the encoding changes). */
    let pending = 0; // the previous stream's wait, replaced by a new one
    function applyWhenLive(sourceId, resolution, fps) {
      const engine = store('MediaEngineStore'), settings = store('ApplicationStreamingSettingsStore');
      const flux = dispatcher();
      if (!engine || !settings || !flux) return;
      clearInterval(pending);
      let tries = 0;
      // Wait until Discord streams our source, then apply the choice once. Only for our own
      // source id: a different one is another (older) share, which must not be touched.
      const timer = (pending = setInterval(() => {
        if (++tries > 60) { clearInterval(timer); report('quality not applied', 'stream never went live'); return; }
        try {
          if (engine.getGoLiveSource()?.desktopSource?.id !== sourceId) return;
          clearInterval(timer);
          flux.dispatch({
            type: 'MEDIA_ENGINE_SET_GO_LIVE_SOURCE',
            settings: {
              desktopSettings: { sourceId, sound: settings.getState().soundshareEnabled },
              qualityOptions: { preset: PRESET_CUSTOM, resolution, frameRate: fps },
              context: 'stream',
            },
          });
        } catch (e) { clearInterval(timer); report('quality not applied', String(e)); }
      }, 250));
    }

    /** What was found, for the helper's debug log. */
    function diagnose() {
      const r = wreq();
      const names = ['UserStore', 'ChannelStore', 'GuildStore', 'SelectedChannelStore', 'ApplicationStreamingSettingsStore', 'MediaEngineStore'];
      const out = {
        vencord: !!vc(),
        vencordFindStore: typeof vc()?.findStore,
        shelterStores: !!sh()?.stores,
        shelterDispatcher: !!sh()?.dispatcher,
        chunkArray: typeof window.webpackChunkdiscord_app,
        require: !!r,
        cached: Object.keys(r?.c || {}).length,
        factories: Object.keys(r?.m || {}).length,
        dispatcher: !!dispatcher(),
        canStream: !!canStreamWith(),
        stores: Object.fromEntries(names.map((n) => [n, !!store(n)])),
      };
      // A sample of store names, in case Discord renamed one.
      const seen = new Set();
      for (const e of exportsAll()) {
        try { if (typeof e?.getName === 'function') seen.add(String(e.getName())); } catch { /* ignore */ }
        if (seen.size > 400) break;
      }
      out.storeNames = [...seen].filter((n) => /Stream|MediaEngine|User|Channel|Guild/.test(n)).slice(0, 40);
      return out;
    }

    return { options, choose, chooseSound, applyWhenLive, diagnose, RESOLUTIONS, FPS };
  })();

  // ---- window picker -------------------------------------------------------------------
  function el(tag, style, text) {
    const e = document.createElement(tag);
    Object.assign(e.style, style);
    if (text != null) e.textContent = text;
    return e;
  }

  const thumbColor = { primaries: 'bt709', transfer: 'bt709', matrix: 'bt709', fullRange: false };
  function drawThumb(canvas, msg) {
    try {
      const bin = atob(msg.nv12);
      const data = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) data[i] = bin.charCodeAt(i);
      const frame = new VideoFrame(data, {
        format: 'NV12', codedWidth: msg.width, codedHeight: msg.height, timestamp: 0, colorSpace: thumbColor,
      });
      canvas.width = msg.width;
      canvas.height = msg.height;
      canvas.getContext('2d').drawImage(frame, 0, 0);
      frame.close();
      canvas.style.visibility = 'visible';
    } catch { /* leave the placeholder */ }
  }

  const SETUP_TEXT = 'Streaming games smoothly needs a small helper program. ' + (host.exe
    ? "Click Download, then open dorion-capture.exe from your browser's downloads. Already downloaded it? Just open it."
    : 'Open dorion-capture.exe once.');
  /** The exe version this plugin goes with (VERSION in main.rs). */
  const EXE_VERSION = 4;
  const WAITING_TEXT = 'Waiting for you to open dorion-capture.exe...';

  /** Downloads the exe with the user's own browser, where a finished download can simply be
   *  clicked (Dorion shows nothing when a download finishes). Dorion opens web links there. */
  const download = () => window.open(host.exe.url, '_blank');

  /** Starts the helper through its link type and waits for it. Resolves with the link to it,
   *  'normal' (use Dorion's capture) or null (cancelled).
   *  In shelter the exe may never have been opened: then this asks for that first, because
   *  opening an unknown link type only gives a Windows error.
   *  `forStream`: false for the one-time question when the plugin is first loaded. */
  function startHelper(forStream = true) {
    const firstTime = host.shelter && !host.store.ready;
    return new Promise((resolve) => {
      const overlay = el('div', {
        position: 'fixed', inset: '0', zIndex: '100000', background: 'rgba(0,0,0,.7)',
        display: 'flex', alignItems: 'center', justifyContent: 'center', font: '14px gg sans, sans-serif',
      });
      const box = el('div', {
        background: '#313338', color: '#dbdee1', borderRadius: '8px', width: 'min(440px, 92vw)',
        padding: '16px', boxShadow: '0 8px 24px rgba(0,0,0,.5)',
      });
      const text = el('div', { margin: '8px 0 16px', lineHeight: '1.4' }, firstTime
        ? `${SETUP_TEXT} This card then closes by itself.`
        : 'If Dorion asks to open dorion-capture, allow it.');
      const buttons = el('div', { display: 'flex', flexWrap: 'wrap', gap: '8px' });
      // An iframe, so the page itself never navigates.
      const frame = el('iframe', { display: 'none' });
      let finished = false;
      const done = (v) => {
        if (finished) return;
        finished = true;
        overlay.remove();
        resolve(v);
      };
      const open = () => { frame.src = 'about:blank'; setTimeout(() => { frame.src = HELPER_LINK; }, 0); };
      const add = (label, action, first) => {
        const b = el('button', {
          background: '#4e5058', color: '#fff', border: 'none', borderRadius: '4px', padding: '8px 14px', cursor: 'pointer', font: 'inherit',
        }, label);
        b.onclick = action;
        if (first) { b.style.background = '#5865f2'; buttons.prepend(b); } else buttons.append(b);
      };
      const addDownload = () => {
        if (!host.exe) return;
        add('Download', () => {
          download();
          text.textContent = `${SETUP_TEXT} ${WAITING_TEXT}`;
        }, true);
      };
      if (firstTime) addDownload();
      if (!firstTime) add('Try again', open);
      if (forStream) add("Dorion's normal capture", () => done('normal'));
      add(forStream ? 'Cancel' : 'Later', () => done(null));
      box.append(el('div', { fontSize: '18px', fontWeight: '600', color: '#f2f3f5' }, firstTime ? 'Set up native capture' : 'Starting native capture...'), text, buttons, frame);
      overlay.append(box);
      document.body.append(overlay);
      if (!firstTime) {
        open();
        setTimeout(() => {
          text.textContent = "It hasn't started yet. If you moved or deleted dorion-capture.exe, open it once from its folder.";
          addDownload();
        }, 10000);
      }
      (async () => {
        while (!finished) {
          try {
            const link = await connect();
            host.store.ready = true;
            if (finished) link.close(); else done(link);
          } catch { await new Promise((r) => setTimeout(r, 400)); }
        }
      })();
    });
  }

  // The picker's last choices. Discord's web version forgets its stream settings, so they are kept
  // here: in shelter's storage, or (Dorion plugin) in the page's localStorage, which Discord hides
  // from its own window but not from a frame.
  const CHOICE_KEY = 'native-capture';
  function withStorage(use) {
    const frame = el('iframe', { display: 'none' });
    try {
      document.body.append(frame);
      return use(frame.contentWindow.localStorage);
    } catch { return null; } finally { frame.remove(); }
  }
  function loadChoice() {
    try {
      const text = host.shelter ? host.store.choice : withStorage((s) => s.getItem(CHOICE_KEY));
      return JSON.parse(text || '{}') ?? {};
    } catch { return {}; }
  }
  function saveChoice(change) {
    const text = JSON.stringify({ ...loadChoice(), ...change });
    if (host.shelter) host.store.choice = text;
    else withStorage((s) => s.setItem(CHOICE_KEY, text));
  }

  /** Resolves with { window, resolution, fps, audio } | 'normal' | null (cancelled).
   *  `wantAudio`: whether Discord asked for sound (its stream audio setting). */
  function pick(link, wantAudio) {
    return new Promise((resolve) => {
      const overlay = el('div', {
        position: 'fixed', inset: '0', zIndex: '100000', background: 'rgba(0,0,0,.7)',
        display: 'flex', alignItems: 'center', justifyContent: 'center', font: '14px gg sans, sans-serif',
      });
      const box = el('div', {
        background: '#313338', color: '#dbdee1', borderRadius: '8px', width: 'min(760px, 92vw)',
        maxHeight: '82vh', display: 'flex', flexDirection: 'column', boxShadow: '0 8px 24px rgba(0,0,0,.5)',
      });
      const head = el('div', { padding: '16px 16px 4px', fontSize: '18px', fontWeight: '600', color: '#f2f3f5' }, 'Share a window or screen (native capture)');
      const sub = el('div', { padding: '0 16px 10px', fontSize: '12px', color: '#b5bac1' }, 'Keeps streaming smoothly while the game is in front.');
      const grid = el('div', {
        overflowY: 'auto', padding: '4px 12px 12px', display: 'grid', gap: '10px',
        gridTemplateColumns: 'repeat(auto-fill, minmax(210px, 1fr))',
      });
      const foot = el('div', {
        display: 'flex', flexWrap: 'wrap', gap: '8px', padding: '12px 16px', alignItems: 'center', borderTop: '1px solid #3f4147',
      });
      const btn = (label) => el('button', {
        background: '#4e5058', color: '#fff', border: 'none', borderRadius: '4px', padding: '8px 14px', cursor: 'pointer', font: 'inherit',
      }, label);
      const select = () => el('select', {
        background: '#1e1f22', color: '#dbdee1', border: '1px solid #3f4147', borderRadius: '4px', padding: '6px 8px', font: 'inherit',
      });

      // Quality: only what Discord allows this account. Starts with the last choice made here, or
      // else Discord's own setting. Saved when the user changes something, or shares for the first
      // time; not on every share, so a server that allows less doesn't overwrite the choice.
      const last = loadChoice();
      const q = discord.options();
      // If the quality choice can't be offered, say why in the helper's debug log (when it's on).
      if (!q) {
        try { link.send({ cmd: 'report', text: 'discord internals (quality hidden): ' + JSON.stringify(discord.diagnose()) }); } catch { /* ignore */ }
      }
      const resSel = select(), fpsSel = select();
      const quality = el('div', { display: 'flex', gap: '8px', alignItems: 'center', marginRight: 'auto' });
      if (q) {
        const okRes = discord.RESOLUTIONS.filter(([r]) => discord.FPS.some(([f]) => q.allowed(r, f)));
        for (const [v, label] of okRes) resSel.append(new Option(label, String(v)));
        let wantFps = last.fps ?? q.current.fps;
        const fillFps = () => {
          const r = Number(resSel.value);
          const ok = discord.FPS.filter(([f]) => q.allowed(r, f));
          fpsSel.textContent = '';
          for (const [v, label] of ok) fpsSel.append(new Option(label, String(v)));
          // The wanted rate, or the closest one below it that is allowed.
          const best = ok.filter(([f]) => f <= wantFps).pop() ?? ok[0];
          if (best) fpsSel.value = String(best[0]);
        };
        const wantRes = [last.resolution, q.current.resolution].find((v) => okRes.some(([r]) => r === v));
        if (wantRes != null) resSel.value = String(wantRes);
        fillFps();
        resSel.onchange = () => { saveChoice({ resolution: Number(resSel.value) }); fillFps(); };
        fpsSel.onchange = () => { wantFps = Number(fpsSel.value); saveChoice({ fps: wantFps }); };
        if (okRes.length) quality.append(el('span', { fontSize: '12px', color: '#b5bac1' }, 'Quality'), resSel, fpsSel);
      }
      // Stream audio: only the shared app's sound (needs a track generator for audio).
      const sound = el('input', { margin: '0', cursor: 'pointer' });
      sound.type = 'checkbox';
      sound.checked = last.audio ?? !!wantAudio;
      sound.onchange = () => saveChoice({ audio: sound.checked });
      if (typeof MediaStreamTrackGenerator === 'function') {
        const label = el('label', { display: 'flex', gap: '6px', alignItems: 'center', fontSize: '12px', color: '#b5bac1', cursor: 'pointer' });
        label.append(sound, 'Stream audio');
        label.title = "A window: only that app's sound. A whole screen: all sound except Dorion's.";
        quality.append(label);
      }

      const done = (v) => { link.onjson = null; overlay.remove(); resolve(v); };
      const refresh = btn('Refresh');
      const normal = btn("Dorion's normal capture");
      const cancel = btn('Cancel');
      refresh.onclick = () => load();
      normal.onclick = () => done('normal');
      cancel.onclick = () => done(null);
      overlay.onclick = (e) => { if (e.target === overlay) done(null); };
      link.onclose = () => done(null);

      let canvases = new Map();
      link.onjson = (msg) => {
        if (msg.event === 'windows') {
          all = msg.windows || [];
          update.style.display = host.exe && !(msg.version >= EXE_VERSION) ? 'flex' : 'none';
          show();
        }
        else if (msg.event === 'thumb' && msg.nv12 && canvases.has(msg.id)) drawThumb(canvases.get(msg.id), msg);
      };

      // The plugin updates itself, the exe doesn't.
      const update = el('div', {
        display: 'none', margin: '0 16px 10px', padding: '8px 10px', gap: '10px', alignItems: 'center',
        background: '#2b2d31', borderRadius: '4px', fontSize: '12px',
      });
      if (host.exe) {
        const get = btn('Download');
        get.onclick = download;
        update.append(el('span', { flex: '1' }, 'There is a new dorion-capture.exe. '
          + "Download it, open it from your browser's downloads, then use Go Live again."), get);
      }

      // Two tabs: windows and whole screens. Starts with the one used last.
      let all = [];
      let tab = last.tab === 'screens' ? 'screens' : 'windows';
      const isScreen = (w) => String(w.id).startsWith('screen:');
      const tabs = el('div', { display: 'none', gap: '16px', margin: '0 16px 10px', borderBottom: '1px solid #3f4147' });
      const tabButtons = [['windows', 'Windows'], ['screens', 'Screens']].map(([name, label]) => {
        const b = el('button', {
          background: 'none', border: 'none', borderBottom: '2px solid transparent', padding: '6px 2px', cursor: 'pointer', font: 'inherit',
        }, label);
        b.onclick = () => {
          if (tab === name) return;
          tab = name;
          saveChoice({ tab });
          show();
        };
        tabs.append(b);
        return [name, b];
      });

      function show() {
        const old = !all.some(isScreen); // an exe without whole screens
        tabs.style.display = old ? 'none' : 'flex';
        const screens = !old && tab === 'screens';
        for (const [name, b] of tabButtons) {
          const on = (name === 'screens') === screens;
          b.style.color = on ? '#f2f3f5' : '#949ba4';
          b.style.borderBottomColor = on ? '#5865f2' : 'transparent';
        }
        const windows = all.filter((w) => isScreen(w) === screens);
        grid.scrollTop = 0;
        grid.textContent = '';
        canvases = new Map();
        for (const w of windows) {
          const card = el('div', {
            borderRadius: '6px', cursor: 'pointer', padding: '6px', background: '#2b2d31',
            display: 'flex', flexDirection: 'column', gap: '6px', border: '2px solid transparent',
          });
          const frame = el('div', {
            aspectRatio: '16 / 9', background: '#1e1f22', borderRadius: '4px',
            display: 'flex', alignItems: 'center', justifyContent: 'center', overflow: 'hidden',
          });
          const canvas = el('canvas', { maxWidth: '100%', maxHeight: '100%', visibility: 'hidden' });
          frame.append(canvas);
          canvases.set(w.id, canvas);
          card.append(
            frame,
            el('span', { color: '#f2f3f5', whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }, w.title),
            el('span', { fontSize: '12px', color: '#949ba4', marginTop: '-4px' }, w.process),
          );
          card.title = w.title;
          card.onmouseenter = () => (card.style.borderColor = '#5865f2');
          card.onmouseleave = () => (card.style.borderColor = 'transparent');
          card.onclick = () => {
            const resolution = q && resSel.value !== '' ? Number(resSel.value) : null;
            const fps = q && fpsSel.value !== '' ? Number(fpsSel.value) : null;
            const saved = loadChoice();
            saveChoice({ resolution: saved.resolution ?? resolution, fps: saved.fps ?? fps, audio: saved.audio ?? sound.checked });
            done({ window: w, resolution, fps, audio: sound.checked && typeof MediaStreamTrackGenerator === 'function' });
          };
          grid.append(card);
        }
        if (!windows.length) grid.textContent = 'No windows found.';
        else link.send({ cmd: 'thumbs', ids: windows.map((w) => w.id) });
      }

      function load() {
        grid.textContent = 'Loading...';
        link.send({ cmd: 'list' });
      }

      foot.append(quality, refresh, normal, cancel);
      box.append(head, sub, update, tabs, grid, foot);
      overlay.append(box);
      document.body.append(overlay);
      load();
    });
  }

  // ---- output track --------------------------------------------------------------------
  /** Returns { track, write(frame) }: a video track that shows each written VideoFrame. */
  function makeOutput(fps) {
    if (typeof MediaStreamTrackGenerator === 'function') {
      const track = new MediaStreamTrackGenerator({ kind: 'video' });
      const writer = track.writable.getWriter();
      return {
        track,
        write(frame) {
          // If the encoder is behind, drop instead of queueing (keeps latency low).
          if (writer.desiredSize !== null && writer.desiredSize <= 0) return frame.close();
          writer.write(frame).catch(() => {});
        },
      };
    }
    // Fallback: draw into a canvas that Discord samples.
    const canvas = document.createElement('canvas');
    canvas.width = 1280;
    canvas.height = 720;
    const ctx = canvas.getContext('2d', { alpha: false, desynchronized: true });
    const track = canvas.captureStream(fps).getVideoTracks()[0];
    return {
      track,
      write(frame) {
        if (canvas.width !== frame.codedWidth || canvas.height !== frame.codedHeight) {
          canvas.width = frame.codedWidth;
          canvas.height = frame.codedHeight;
        }
        ctx.drawImage(frame, 0, 0);
        frame.close();
      },
    };
  }

  // ---- scaling -------------------------------------------------------------------------
  // When Discord streams at a lower quality (e.g. 720p) it asks WebRTC to shrink our frames
  // (scaleResolutionDownBy). WebRTC can then end up with odd sizes (1840x1080 / 1.5 = 1227x720)
  // that H.264 encoders refuse. Instead, the helper produces the smaller size itself (always
  // even, scaled on the GPU straight from the window) and WebRTC is told not to scale.
  // The same goes for size limits set with applyConstraints (handled per track in startStream).
  const ours = new WeakMap(); // our track -> { resize(scale) }
  const origSetParameters = RTCRtpSender.prototype.setParameters;
  RTCRtpSender.prototype.setParameters = function (params, ...rest) {
    try {
      const own = this.track && ours.get(this.track);
      if (own && params?.encodings?.length) {
        const s = params.encodings[0].scaleResolutionDownBy;
        own.resize(typeof s === 'number' && s > 1 ? s : 1);
        for (const enc of params.encodings) {
          if (enc.scaleResolutionDownBy !== undefined) enc.scaleResolutionDownBy = 1;
        }
      }
    } catch { /* never break Discord's call */ }
    return origSetParameters.call(this, params, ...rest);
  };

  // ---- stream --------------------------------------------------------------------------
  function startStream(link, win, fps, maxHeight, withAudio) {
    const out = makeOutput(fps);
    // Sound: a second track, fed with the app's audio as it arrives (dropped if behind).
    const sound = withAudio ? new MediaStreamTrackGenerator({ kind: 'audio' }) : null;
    const soundWriter = sound?.writable.getWriter();
    const track = out.track;
    // Games: when bandwidth is short, keep the frame rate and lower the resolution instead of
    // the screen-share default (keep resolution, drop frames).
    track.contentHint = 'motion';
    const originalStop = track.stop.bind(track);
    let ended = false;

    // Timing report to the helper once a second (only logged when its debug log is on).
    const stats = { recv: 0, writeMs: 0, maxGap: 0, last: 0 };
    const statsTimer = setInterval(() => {
      link.send({ cmd: 'stats', recv: stats.recv, draw_ms: stats.recv ? stats.writeMs / stats.recv : 0, max_gap_ms: stats.maxGap });
      stats.recv = 0; stats.writeMs = 0; stats.maxGap = 0;
    }, 1000);

    const finish = (fromHelper) => {
      if (ended) return;
      ended = true;
      clearInterval(statsTimer);
      link.send({ cmd: 'stop' });
      link.close();
      originalStop();
      sound?.stop();
      // Tell Discord the share ended (as when a captured window closes).
      if (fromHelper) track.dispatchEvent(new Event('ended'));
    };
    track.stop = () => finish(false);

    // Discord limits the stream size in two ways: a scale factor on the sender, and a size box
    // (e.g. 1280x720 for 720p) through track.applyConstraints. Chromium would shrink our frames
    // to fit without rounding to even sizes (1282x752 -> 1227x720), which H.264 encoders refuse.
    // So the helper produces a size that already fits the box, always even.
    let full = null; // output size while unlimited, learned from the frames
    let scale = 1;
    let box = { w: Infinity, h: Infinity };
    let sentHeight = maxHeight;
    const update = () => {
      let target = maxHeight;
      if (full) {
        const h = Math.min(full.h / scale, box.h, (box.w * full.h) / full.w);
        if (h < full.h) target = Math.floor(h);
      } else if (scale > 1 || box.h < maxHeight) {
        target = Math.floor(Math.min(maxHeight / scale, box.h));
      }
      if (target === sentHeight) return;
      sentHeight = target;
      link.send({ cmd: 'resize', max_height: target });
      console.log('[native-capture] stream limit', { scale, box, full }, '-> helper height', target);
    };
    ours.set(track, { resize(s) { scale = s; update(); } });

    const limit = (v) => {
      if (typeof v === 'number') return v;
      if (v && typeof v === 'object') return v.max ?? v.exact ?? v.ideal ?? Infinity;
      return Infinity;
    };
    // Discord's web code sizes the stream from the shared track's constraints (as a real
    // screen share has from getDisplayMedia). A generated track has none, so Discord would
    // fall back to 1280x720 at its low bitrate: report the size we capture at instead.
    let constraints = {
      width: { max: Math.round((maxHeight * 16) / 9) }, height: { max: maxHeight }, frameRate: { max: fps },
    };
    track.getConstraints = () => JSON.parse(JSON.stringify(constraints));
    const originalApply = track.applyConstraints.bind(track);
    track.applyConstraints = (c = {}) => {
      try {
        constraints = { ...constraints, ...c };
        box = { w: limit(c.width), h: limit(c.height) };
        update();
      } catch { /* keep Discord's call working */ }
      return originalApply(c);
    };

    link.onframe = (frame) => {
      if (sentHeight === maxHeight) {
        const known = full;
        full = { w: frame.codedWidth, h: frame.codedHeight };
        if (!known) update(); // a limit set before the first frame can now be applied exactly
      }
      const now = performance.now();
      if (stats.last) stats.maxGap = Math.max(stats.maxGap, now - stats.last);
      stats.last = now;
      stats.recv++;
      if (ended) return frame.close();
      out.write(frame);
      stats.writeMs += performance.now() - now;
    };
    link.onaudio = (data) => {
      if (ended || !soundWriter || (soundWriter.desiredSize !== null && soundWriter.desiredSize <= 0)) return data.close();
      soundWriter.write(data).catch(() => {});
    };
    link.onjson = (msg) => {
      if (msg.event === 'audio_error') {
        // The picture keeps going; only the sound is missing.
        console.warn('[native-capture] no stream audio:', msg.message);
        report('audio failed', msg.message);
        return;
      }
      if (msg.event === 'ended' || msg.event === 'error') {
        if (msg.event === 'error') console.warn('[native-capture]', msg.message);
        finish(true);
      }
    };
    link.onclose = () => finish(true);

    link.send({ cmd: 'start', id: win.id, fps, max_height: maxHeight, audio: !!sound });
    console.log('[native-capture] sharing', win.process, `${fps} fps, max ${maxHeight}p`,
      typeof MediaStreamTrackGenerator === 'function' ? '(track generator)' : '(canvas)');
    return new MediaStream(sound ? [track, sound] : [track]);
  }

  md.getDisplayMedia = async function (options = {}) {
    let link;
    try {
      link = await connect();
      host.store.ready = true;
    } catch {
      link = await startHelper();
      if (link === 'normal') return originalGetDisplayMedia(options);
      if (!link) throw new DOMException('Share cancelled', 'NotAllowedError');
    }
    const choice = await pick(link, !!options.audio);
    if (choice === 'normal') {
      link.close();
      return originalGetDisplayMedia(options);
    }
    if (!choice) {
      link.close();
      throw new DOMException('Share cancelled', 'NotAllowedError');
    }
    const v = typeof options.video === 'object' ? options.video : {};
    let fps = Math.min(60, Math.max(5, Math.round(num(v.frameRate, 30))));
    let maxHeight = Math.min(2160, Math.max(360, Math.round(num(v.height, 1080))));
    // Screens already have "screen:" in their id.
    const sourceId = String(choice.window.id).startsWith('screen:') ? `${choice.window.id}:0` : `window:${choice.window.id}:0`;
    if (choice.resolution != null && choice.fps != null) {
      // Quality picked in our list: capture at that size and rate, and tell Discord.
      fps = choice.fps;
      maxHeight = choice.resolution === 0 ? 2160 : choice.resolution;
      discord.choose(choice.resolution, choice.fps);
      discord.applyWhenLive(sourceId, choice.resolution, choice.fps);
    }
    discord.chooseSound(choice.audio);
    const stream = startStream(link, choice.window, fps, maxHeight, choice.audio);
    // Discord uses the track label as the source id ("window:..." = a shared window).
    try { Object.defineProperty(stream.getVideoTracks()[0], 'label', { value: sourceId, configurable: true }); } catch { /* ignore */ }
    return stream;
  };

  // ---- diagnostics ---------------------------------------------------------------------
  // Short notes for the helper's debug log (only kept when DORION_CAPTURE_LOG is set).
  async function report(kind, data) {
    try {
      const link = await connect();
      link.send({ cmd: 'report', text: `${kind}: ${JSON.stringify(data)}` });
      setTimeout(() => link.close(), 500);
    } catch { /* helper not running */ }
  }

  // Shelter: ask for the one-time step as soon as the plugin is first loaded, not only when the
  // user is about to stream. Asked once; Go Live asks again if it was skipped.
  let stopped = false;
  (async () => {
    if (!host.shelter || host.store.ready) return;
    let link = null;
    try {
      link = await connect();
      host.store.ready = true;
    } catch {
      if (stopped || host.store.asked) return;
      host.store.asked = true;
      link = await startHelper(false);
    }
    link?.close();
  })();

  /** Settings page: setup, whether the helper runs, and its buttons. Everything happens in this
   *  page; it never opens the setup card on top. */
  function settings() {
    const page = el('div', { color: 'var(--text-default, #dbdee1)', font: '14px gg sans, sans-serif', lineHeight: '1.4' });
    const status = el('div', { marginBottom: '12px' }, 'Checking...');
    const row = el('div', { display: 'flex', flexWrap: 'wrap', gap: '8px' });
    const note = el('div', { marginTop: '12px' });
    const frame = el('iframe', { display: 'none' }); // opens the link type
    let starting = false;
    let removed = false;

    const button = (label, action) => {
      const b = el('button', {
        background: '#4e5058', color: '#fff', border: 'none', borderRadius: '4px', padding: '8px 14px', cursor: 'pointer', font: 'inherit',
      }, label);
      b.onclick = action;
      row.append(b);
      return b;
    };
    /** Connects to the helper, starting it first if needed. Resolves with null if that fails. */
    const reach = async () => {
      if (starting) return null;
      starting = true;
      note.textContent = '';
      try {
        const link = await connect().catch(() => null);
        if (link) return link;
        status.textContent = 'Starting dorion-capture...';
        frame.src = 'about:blank';
        setTimeout(() => { frame.src = HELPER_LINK; }, 0);
        for (const end = Date.now() + 10000; Date.now() < end && page.isConnected;) {
          const started = await connect().catch(() => null);
          if (started) return started;
          await new Promise((r) => setTimeout(r, 400));
        }
        note.textContent = "It hasn't started. If you moved or deleted dorion-capture.exe, open it once from its folder.";
        return null;
      } finally {
        starting = false;
        check();
      }
    };

    const start = button('Start', async () => { (await reach())?.close(); });
    const get = host.exe ? button('Download', () => {
      download();
      note.textContent = host.store.ready ? "Open the new dorion-capture.exe from your browser's downloads." : WAITING_TEXT;
    }) : null;
    // These go through the exe: the page itself can't touch files or Windows settings.
    const folder = button('Open folder', async () => {
      const link = await reach();
      if (!link) return;
      link.send({ cmd: 'folder' });
      setTimeout(() => link.close(), 500);
    });
    const uninstall = button('Uninstall', async () => {
      const link = await reach();
      if (!link) return;
      link.onjson = (msg) => {
        if (msg.event === 'removed') {
          removed = true;
          host.store.ready = false;
          check();
        }
        if (msg.event === 'removed' || msg.event === 'kept') link.close();
      };
      link.send({ cmd: 'uninstall' }); // the exe asks for confirmation
    });

    async function check() {
      let running = false;
      if (!removed) {
        try { (await connect()).close(); running = true; } catch { /* not running */ }
      }
      if (removed) {
        row.style.display = note.style.display = 'none';
        status.textContent = 'Uninstalled. Delete dorion-capture.exe in the folder that just opened, then delete this plugin in shelter.';
        return;
      }
      if (running) {
        if (!host.store.ready) note.textContent = ''; // just set up
        host.store.ready = true;
      }
      if (starting) return;
      const ready = host.store.ready;
      start.style.display = ready && !running ? '' : 'none';
      if (get) get.style.display = '';
      folder.style.display = uninstall.style.display = ready ? '' : 'none';
      start.style.background = '#5865f2';
      if (get) get.style.background = ready ? '#4e5058' : '#5865f2';
      status.textContent = running ? 'dorion-capture is running. Go Live uses it.'
        : ready ? 'dorion-capture is not running. Go Live starts it when needed.' : SETUP_TEXT;
    }
    for (const b of row.children) b.style.display = 'none'; // until checked
    page.append(status, row, note, frame);
    check();
    // Keep it current while the page is open.
    const timer = setInterval(() => { if (page.isConnected) check(); else clearInterval(timer); }, 2000);
    return page;
  }

  console.log('[native-capture] ready');
  const stop = () => {
    stopped = true;
    if (ownGetDisplayMedia) Object.defineProperty(md, 'getDisplayMedia', ownGetDisplayMedia);
    else delete md.getDisplayMedia;
    RTCRtpSender.prototype.setParameters = origSetParameters;
    window.__nativeCapture = other;
  };
  return { stop, settings };
})({ shelter: false, store: {}, exe: null });
