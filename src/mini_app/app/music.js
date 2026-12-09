"use strict";

// Spotify track for each story group; wrapped.js tags every slide with one of these ids.
// Logged-out listeners only get ~30 s previews, so each group has a single track.
const MUSIC_TRACKS = {
  // Cover, Messages: Brian Tyler, Formula 1 Theme
  opening: "spotify:track:5r7egnfTIQjaKSGREhIky9",
  // Your Grand Prix, Grid attendance, Teammate, Pit wall: Sim Dane, Gangsta Guenther: Paddock Diss Track
  personal: "spotify:track:1KeIqGJm52Ly8I39Vztucd",
  // Parts supplier, Your driver: Sade, Smooth Operator
  supplier: "spotify:track:1Hv1VTm8zeOeybub15mA2R",
  // Chat Constructors' Championship, Messages per round, Link economy: Hans Zimmer, F1
  group: "spotify:track:27qC3KK5wjQzyNenY53fep",
  // Finale and the timing sheet: Fleetwood Mac, The Chain
  finale: "spotify:track:5e9TFTbltYBg2xThimr0rU",
};

/**
 * Background music through Spotify's iFrame API. Never throws and never delays the story.
 *
 * - `Music.start()`: the opening tap; call synchronously inside the click handler so
 *   `play()` runs inside the user gesture. Only the first call does anything.
 * - `Music.toggle()`: the mute/unmute control, also a fresh gesture.
 * - `Music.setGroup(id)`: the story entered a slide of group `id`.
 * - `Music.state`: "off" | "on" | "unavailable"; every change is also dispatched on
 *   `window` as a `wrapped-music` CustomEvent with the state as `detail`.
 *
 * The player strip toggles `music-strip` on <html> while playback is confirmed.
 */
window.Music = (() => {
  const API_URL = "https://open.spotify.com/embed/iframe-api/v1";
  const READY_TIMEOUT_MS = 8000;
  const START_TIMEOUT_MS = 4000;

  const root = document.documentElement;
  let state = "off";
  let controller = null;
  let ready = false;
  let attempted = false;
  let confirmed = false;
  let group = "opening";
  let loadedUri = MUSIC_TRACKS.opening;
  let startTimer = 0;
  let readyTimer = 0;

  const setState = (next) => {
    if (next !== "on") root.classList.remove("music-strip");
    if (state === next) return;
    state = next;
    try {
      window.dispatchEvent(new CustomEvent("wrapped-music", { detail: state }));
    } catch {
      // A listener failing must not affect playback state.
    }
  };

  const unavailable = () => {
    clearTimeout(startTimer);
    clearTimeout(readyTimer);
    setState("unavailable");
  };

  // Loads the current group's track if the embed holds another one.
  const syncUri = () => {
    const uri = MUSIC_TRACKS[group];
    if (!uri || uri === loadedUri) return;
    loadedUri = uri;
    controller.loadUri(uri);
  };

  // Plays now when the embed is ready, else as soon as it is. If no playback is
  // reported in time (autoplay blocked, preview limits), falls back to off so the
  // toggle can retry with a fresh gesture.
  const attempt = () => {
    if (state === "unavailable") return;
    confirmed = false;
    setState("on");
    clearTimeout(startTimer);
    startTimer = setTimeout(() => {
      if (confirmed) return;
      setState("off");
      try {
        controller?.pause();
      } catch {
        // Already stopped.
      }
    }, START_TIMEOUT_MS);
    if (!ready) return;
    syncUri();
    controller.play();
  };

  const onReady = () => {
    ready = true;
    clearTimeout(readyTimer);
    if (state === "unavailable") setState("off");
    if (state === "on") attempt();
  };

  const onUpdate = (event) => {
    const data = event?.data;
    if (!data || data.isPaused !== false) return;
    // Right after a track switch the previous track may still report; it doesn't
    // confirm that the new one plays.
    if (data.playingURI && data.playingURI !== loadedUri) return;
    if (state !== "on") {
      controller.pause();
      return;
    }
    confirmed = true;
    clearTimeout(startTimer);
    root.classList.add("music-strip");
  };

  const load = () => {
    const strip = document.createElement("div");
    strip.className = "player";
    const host = document.createElement("div");
    strip.append(host);
    document.body.append(strip);

    window.onSpotifyIframeApiReady = (IFrameAPI) => {
      try {
        loadedUri = MUSIC_TRACKS[group];
        IFrameAPI.createController(host, { uri: loadedUri, width: "100%", height: 80 }, (created) => {
          try {
            controller = created;
            controller.addListener("ready", guard(onReady));
            controller.addListener("playback_update", guard(onUpdate));
          } catch {
            unavailable();
          }
        });
      } catch {
        unavailable();
      }
    };

    const script = document.createElement("script");
    script.src = API_URL;
    script.async = true;
    script.onerror = unavailable;
    document.head.append(script);
    readyTimer = setTimeout(() => {
      if (!ready) unavailable();
    }, READY_TIMEOUT_MS);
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

  try {
    load();
  } catch {
    unavailable();
  }

  return {
    get state() {
      return state;
    },
    start: guard(() => {
      if (attempted) return;
      attempted = true;
      attempt();
    }),
    toggle: guard(() => {
      if (state === "unavailable") return;
      attempted = true;
      if (state !== "on") {
        attempt();
        return;
      }
      clearTimeout(startTimer);
      setState("off");
      controller?.pause();
    }),
    setGroup: guard((id) => {
      if (!Object.hasOwn(MUSIC_TRACKS, id) || id === group) return;
      group = id;
      if (!ready || state === "unavailable") return;
      // A switch can be blocked like the first play (a swipe is no user gesture),
      // so it goes through the same confirmation and fallback.
      if (state === "on") attempt();
      else syncUri();
    }),
  };
})();
