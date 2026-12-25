"use strict";

// Deezer track ids for each story group; wrapped.js tags every slide with one of these
// group ids. Each track plays its 30-second Deezer preview, and a group chains its
// previews in order and then starts over, so the music never stops after 30 seconds.
const MUSIC_TRACKS = {
  // Cover, Messages
  opening: [
    475644542, // Brian Tyler, Formula 1 Theme
    3434062721, // Tate McRae, Just Keep Watching
  ],
  // Your Grand Prix, Grid attendance, Teammate, Pit wall, Reserve driver
  personal: [
    925328462, // Sim Dane, Gangsta Guenther: Paddock Diss Track
    1016726252, // Sim Dane, Guenther Haas Returned (feat. Perez)
    3434062691, // Don Toliver, Lose My Mind
  ],
  // Parts supplier, Your driver
  supplier: [
    // Plays on its own, looping its preview. The preview covers about 0:48 to 1:18 of
    // the song, before the chorus at 1:52, so it cannot start at the chorus.
    1030591232, // Sade, Smooth Operator
  ],
  // Chat Constructors' Championship, Messages per round, Link economy
  group: [
    63480992, // Fleetwood Mac, The Chain
    3434062711, // Ed Sheeran, Drive
    71954493, // Leonard Bernstein, Bizet: Carmen Suite No. 1, Les Toréadors
  ],
  // Guenther's verdict, Finale and the timing sheet
  finale: [
    3440514971, // Hans Zimmer, F1
    647229582, // Hans Zimmer, Lost but Won
  ],
};

// Driver-specific overrides for the "Your driver" slide, keyed by F1 driver code.
const DRIVER_TRACKS = {
  VER: [
    2464838215, // Carte Blanq, Nils Van Zandt & Maxx Power, 33 Max Verstappen
  ],
};

for (const [code, tracks] of Object.entries(DRIVER_TRACKS)) {
  MUSIC_TRACKS[`driver:${code}`] = tracks;
}

/**
 * Background music: 30-second previews played through Web Audio, so the page sets the
 * volume itself (iOS ignores `HTMLMediaElement.volume`). Never throws and never delays
 * the story.
 *
 * - `Music.start()`: the opening tap; call synchronously inside the click handler so the
 *   audio context starts inside the user gesture. Only the first call does anything.
 * - `Music.toggle()`: the mute/unmute control, also a fresh gesture.
 * - `Music.setGroup(id)`: the story entered a slide of group `id`.
 * - `Music.driverGroup(code)`: the music group for driver code `code`, or `null` if none.
 * - `Music.duck(active)`: dips the music under other sounds while `active`.
 * - `Music.state`: "off" | "on" | "unavailable".
 * - `Music.muted`: whether the user turned the music off, unlike an "off" after a failure.
 * - `Music.track`: the playing or next track, `{ title, artist, link }`, or `null`.
 *
 * Every change of state or track is dispatched on `window` as a `wrapped-music`
 * CustomEvent whose `detail` is `{ state, track }`.
 */
window.Music = (() => {
  // Well below full scale; previews are mastered loud.
  const VOLUME = 0.22;
  // Share of VOLUME left while ducked.
  const DUCKED = 0.15;
  // A preview URL this close to expiry is refreshed before it is fetched.
  const EXPIRY_MARGIN_S = 30;
  const CROSSFADE_S = 2.5;
  const TOGGLE_FADE_S = 0.25;
  const DUCK_FADE_S = 0.4;

  let state = "off";
  let attempted = false;
  let muted = false;
  let group = "opening";
  /** @type {Record<string, Array<{ title: string, artist: string, link: string, url: string, expires: number }>> | null} */
  let groups = null;
  let catalogPromise = null;
  let audio = null;
  let current = null;
  let advanceTimer = 0;
  let suspendTimer = 0;
  let playToken = 0;
  let ducked = false;
  // Next index into each group's list, so returning to a group continues it.
  const cursor = {};
  // Decoded previews by URL; only the playing and the next one are kept.
  const buffers = new Map();

  const nextTrack = (id) => {
    const list = groups?.[id];
    return list?.length ? list[(cursor[id] ?? 0) % list.length] : null;
  };
  const shownTrack = () => {
    const track = current?.group === group ? current.track : nextTrack(group);
    return track ? { title: track.title, artist: track.artist, link: track.link } : null;
  };

  const emit = () => {
    try {
      window.dispatchEvent(new CustomEvent("wrapped-music", { detail: { state, track: shownTrack() } }));
    } catch {
      // A listener failing must not affect playback.
    }
  };
  const setState = (next) => {
    if (state === next) return;
    state = next;
    emit();
  };

  const stopAll = () => {
    clearTimeout(advanceTimer);
    clearTimeout(suspendTimer);
    playToken += 1;
    try {
      current?.source.stop();
    } catch {
      // Never started or already stopped.
    }
    current = null;
    void audio?.context.close().catch(() => {});
    audio = null;
  };
  const unavailable = () => {
    stopAll();
    setState("unavailable");
  };

  // Track details and signed preview URLs, looked up by the bot. Tracks without a
  // preview are left out; no playable track at all counts as a failure.
  const loadCatalog = async () => {
    const initData = window.Telegram?.WebApp?.initData ?? "";
    if (!initData) throw new Error("no initData");
    const ids = [...new Set(Object.values(MUSIC_TRACKS).flat())].join(",");
    const response = await fetch(`/api/wrapped/music?tracks=${ids}`, {
      headers: { Authorization: `tma ${initData}` },
    });
    if (!response.ok) throw new Error(`catalog ${response.status}`);
    const body = await response.json();
    const byId = new Map(
      (Array.isArray(body?.tracks) ? body.tracks : []).map((t) => [
        t.id,
        {
          title: String(t.title),
          artist: String(t.artist),
          link: String(t.link),
          url: String(t.preview),
          expires: Number(t.expires),
        },
      ]),
    );
    if (!byId.size) throw new Error("no previews");
    groups = Object.fromEntries(
      Object.entries(MUSIC_TRACKS).map(([id, list]) => [id, list.map((t) => byId.get(t)).filter(Boolean)]),
    );
    emit();
  };
  const expiring = (track) => track.expires - EXPIRY_MARGIN_S < Date.now() / 1000;
  const catalog = () => {
    catalogPromise ??= loadCatalog().catch((error) => {
      catalogPromise = null;
      throw error;
    });
    return catalogPromise;
  };

  const decode = async (url) => {
    const response = await fetch(url);
    if (!response.ok) throw new Error(`preview ${response.status}`);
    const bytes = await response.arrayBuffer();
    return audio.context.decodeAudioData(bytes);
  };
  const buffer = (url) => {
    if (!buffers.has(url)) {
      const pending = decode(url);
      pending.catch(() => buffers.delete(url));
      buffers.set(url, pending);
    }
    return buffers.get(url);
  };
  const keepOnly = (...urls) => {
    for (const url of buffers.keys()) if (!urls.includes(url)) buffers.delete(url);
  };

  const createAudio = () => {
    const Context = window.AudioContext ?? window.webkitAudioContext;
    if (!Context) return null;
    // Safari 17+: play while the ringer switch is on silent, like a video would.
    try {
      if (navigator.audioSession) navigator.audioSession.type = "playback";
    } catch {
      // Not supported.
    }
    const context = new Context();
    const master = context.createGain();
    master.gain.value = 0;
    const duckGain = context.createGain();
    duckGain.gain.value = ducked ? DUCKED : 1;
    duckGain.connect(master).connect(context.destination);
    return { context, master, duckGain };
  };

  const ramp = (param, value, seconds) => {
    const now = audio.context.currentTime;
    param.cancelScheduledValues(now);
    param.setValueAtTime(param.value, now);
    param.linearRampToValueAtTime(value, now + seconds);
  };

  // Crossfades into the next preview of the current group in time for the playing one ending.
  const scheduleAdvance = () => {
    clearTimeout(advanceTimer);
    if (!current || state !== "on") return;
    const left = current.startedAt + current.duration - CROSSFADE_S - audio.context.currentTime;
    advanceTimer = setTimeout(() => void play(group), Math.max(0, left) * 1000);
  };

  // Starts the next preview of `id`, crossfading from the playing one. A newer call
  // supersedes this one while it is still fetching. A track that fails is skipped.
  const play = async (id) => {
    const token = ++playToken;
    clearTimeout(advanceTimer);
    for (let tried = 0; ; tried += 1) {
      if (!groups) {
        try {
          await catalog();
        } catch {
          // Off, not unavailable, so the next tap tries again.
          if (token === playToken) {
            stopAll();
            setState("off");
          }
          return;
        }
        if (token !== playToken) return;
      }
      // Signed URLs expire about 15 minutes after the lookup; get fresh ones, or try
      // the old ones if that fails.
      const upcoming = nextTrack(id);
      if (upcoming && expiring(upcoming)) {
        catalogPromise = null;
        await catalog().catch(() => {});
        if (token !== playToken) return;
      }
      const list = groups[id] ?? [];
      if (tried >= list.length) break;
      const index = (cursor[id] ?? 0) % list.length;
      const track = list[index];
      cursor[id] = index + 1;
      let decoded;
      try {
        decoded = await buffer(track.url);
      } catch {
        if (token !== playToken) return;
        continue;
      }
      if (token !== playToken || !audio) return;
      start(id, track, decoded);
      const following = nextTrack(id);
      keepOnly(track.url, following?.url);
      if (following && !expiring(following)) void buffer(following.url).catch(() => {});
      return;
    }
    // Nothing in this group plays, so the music would stop once the playing preview ends.
    if (token === playToken) unavailable();
  };

  const start = (id, track, decoded) => {
    const { context, duckGain } = audio;
    const source = context.createBufferSource();
    source.buffer = decoded;
    const gain = context.createGain();
    gain.gain.value = 0;
    source.connect(gain).connect(duckGain);
    const startedAt = context.currentTime;
    source.start(startedAt);
    gain.gain.setValueAtTime(0, startedAt);
    gain.gain.linearRampToValueAtTime(1, startedAt + CROSSFADE_S);
    if (current) {
      const previous = current;
      ramp(previous.gain.gain, 0, CROSSFADE_S);
      try {
        previous.source.stop(startedAt + CROSSFADE_S + 0.05);
      } catch {
        // Already stopped.
      }
    }
    current = { group: id, track, source, gain, startedAt, duration: decoded.duration };
    scheduleAdvance();
    emit();
  };

  // Turns the music on from a user gesture: the context must be created or resumed
  // synchronously inside it.
  const turnOn = () => {
    muted = false;
    clearTimeout(suspendTimer);
    if (!audio) {
      audio = createAudio();
      if (!audio) {
        unavailable();
        return;
      }
    }
    const { context, master } = audio;
    const resumed = context.resume();
    setState("on");
    ramp(master.gain, VOLUME, TOGGLE_FADE_S);
    // The story may have moved to another group while the music was off.
    if (current?.group === group) scheduleAdvance();
    else void play(group);
    // Autoplay blocked despite the gesture: fall back to off so the toggle can retry.
    void resumed
      .then(() => {
        if (context.state !== "running" && state === "on") setState("off");
      })
      .catch(() => {
        if (state === "on") setState("off");
      });
  };

  const turnOff = () => {
    muted = true;
    setState("off");
    clearTimeout(advanceTimer);
    if (!audio) return;
    const { context, master } = audio;
    ramp(master.gain, 0, TOGGLE_FADE_S);
    clearTimeout(suspendTimer);
    suspendTimer = setTimeout(
      () => {
        if (state !== "on") void context.suspend().catch(() => {});
      },
      TOGGLE_FADE_S * 1000 + 50,
    );
  };

  function guard(fn) {
    return (...args) => {
      try {
        return fn(...args);
      } catch {
        return undefined;
      }
    };
  }

  // Fetch the catalog early so the first tap starts quickly.
  if (!(window.AudioContext ?? window.webkitAudioContext)) state = "unavailable";
  else void catalog().catch(() => {});

  return {
    get state() {
      return state;
    },
    get muted() {
      return muted;
    },
    get track() {
      return guard(shownTrack)() ?? null;
    },
    start: guard(() => {
      if (attempted || state === "unavailable") return;
      attempted = true;
      turnOn();
    }),
    toggle: guard(() => {
      if (state === "unavailable") return;
      attempted = true;
      if (state === "on") turnOff();
      else turnOn();
    }),
    setGroup: guard((id) => {
      if (id === group || !Object.hasOwn(MUSIC_TRACKS, id)) return;
      group = id;
      // Drop any pending preview of the group left, even while the music is off.
      playToken += 1;
      if (state === "on" && audio) void play(group);
      else emit();
    }),
    driverGroup: guard((code) => (code && Object.hasOwn(DRIVER_TRACKS, code) ? `driver:${code}` : null)),
    duck: guard((active) => {
      ducked = Boolean(active);
      if (audio) ramp(audio.duckGain.gain, ducked ? DUCKED : 1, DUCK_FADE_S);
    }),
  };
})();
