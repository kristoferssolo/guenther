"use strict";

// Every user-visible sentence that is not a stat, in Guenther's voice. No numbers here:
// stats always come from the report.
const COPY = {
  cover_hint: "Start the debrief",
  cover_hint_reserve: "Start short debrief",
  messages_quip: "Your team radio breakdown, sorted so I can suffer properly.",
  grand_prix_quip: "This was the weekend you forgot the mute button existed.",
  attendance_quip_full: "Never missed a race weekend, which beats our car reliability.",
  attendance_quip_missed: "Skipped race day like you already had a foking contract.",
  teammate_quip: "Keep it clean in the replies because spare wings cost money.",
  teammate_none: "Nobody stayed in your slipstream long enough to be a teammate.",
  pit_wall_quip: "You lean on reaction spam like it saves fuel.",
  pit_wall_none: "No stickers, no GIFs, just dry text like a stewards bulletin.",
  parts_supplier_quip: "Supplying the garage with links like we run a press office.",
  parts_supplier_none: "You skipped link duty and left the pasting to everyone else.",
  driver_quip: "This driver lives in your chat history without paying sponsorship money.",
  driver_none: "Never mentioned a driver this season, so what are we watching?",
  predictions_label: "Predictions standing",
  championship_quip: "Points for talking during races, since nobody here has a superlicence.",
  messages_per_round_quip: "The chat swings from paddock meltdown to radio silence between rounds.",
  link_economy_quip: "The chat imports internet drama faster than we import spare parts.",
  reserve_title: "Reserve Driver",
  reserve_quip: "Barely warmed the tyres this year, so speak up next season.",
  verdict_title: "Guenther's verdict",
  finale_title: "Season scorecard",
  finale_quip: "Your season readout is filed, so let me lock the foking garage.",
  finale_sheet_link: "Open timing sheet",
  finale_restart: "Replay from start",
  finale_share: "Share your cover to a chat",
  share_failed: "The share stalled in the pit lane, so try again later.",
  sheet_title: "Season Classification",
  // Masthead link to the sheet; short so it fits beside the slide counter at 360px.
  sheet_button: "Timing sheet",
  results_legend:
    "Weekend position by messages. Inverted cell is a weekend win. Colour is each member's livery: their most-mentioned team if unclaimed by anyone ranked higher, otherwise an unused team.",
  music_on: "Music on",
  music_off: "Music off",
  music_unavailable: "No music",
  music_unavailable_note: "Music stalled on the grid. The debrief runs silent.",
  error_unauthorized: "Open this from the bot in Telegram, not out here.",
  error_not_member: "You missed the entry list by staying silent or opting out.",
  error_no_season: "No messages logged for this season yet, so check back later.",
  error_failed: "The server spun into the gravel, so try again later.",
  loading: "Loading telemetry",
};

// Team id from the report → livery colour (the teams' broadcast hues). Keep in sync with
// `LIVERIES` in `crates/wrapped/src/album/theme.rs`.
const LIVERIES = {
  mclaren: "#ff8000",
  ferrari: "#e8002d",
  red_bull: "#3671c6",
  mercedes: "#27f4d2",
  aston_martin: "#229971",
  alpine: "#0093cc",
  williams: "#64c4ff",
  racing_bulls: "#6692ff",
  audi: "#f50537",
  haas: "#b6babd",
  cadillac: "#c6a664",
};
const NO_TEAM = "#6e6e80";
const CARBON = "#15151e";
// Lights-out start: each light turns on with its tone in start-lights.mp3 (measured onsets
// in ms), then holds in silence for LIGHTS_HOLD_MS plus up to LIGHTS_HOLD_JITTER_MS after
// the fifth light (past the 4.61 s clip's end), like a real start.
const LIGHTS_AT_MS = [10, 1011, 2012, 3013, 4015];
const LIGHTS_HOLD_MS = 700;
const LIGHTS_HOLD_JITTER_MS = 700;
// Broadcast start-lights tones; see app/CREDITS.md.
const START_LIGHTS_SOUND = "/wrapped/start-lights.mp3";
const RACE_VOLUME = 0.5;
// Maximum wait for audio decode and resume before running the lights silently.
const AUDIO_WAIT_MS = 500;
// AudioContext clock stall threshold before stopping audio and continuing silently.
const AUDIO_STALL_MS = 250;

(() => {
  const tg = window.Telegram?.WebApp ?? null;
  const app = document.getElementById("app");

  const attempt = (fn) => {
    try {
      return fn();
    } catch {
      return undefined;
    }
  };
  // music.js is optional; nothing it does may break the story.
  const music = (name, ...args) => attempt(() => window.Music?.[name]?.(...args));

  const esc = (value) =>
    String(value ?? "").replace(
      /[&<>"']/g,
      (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c],
    );
  const arr = (value) => (Array.isArray(value) ? value : []);
  const int = (value) => (Number.isFinite(value) ? value : 0);
  const fmt = (n) => int(n).toLocaleString("en-US");
  const reduced = () => attempt(() => matchMedia("(prefers-reduced-motion: reduce)").matches) ?? false;

  const lum = (hex) => {
    const [r, g, b] = [1, 3, 5]
      .map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
      .map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  // Solid black or white text on a livery.
  // Whichever of black or white contrasts more, per WCAG relative luminance.
  const inkOn = (hex) => {
    const l = lum(hex);
    return (l + 0.05) / 0.05 > 1.05 / (l + 0.05) ? "#000" : "#fff";
  };
  // A livery from the report: the team whose colours a member wears.
  const livery = (worn) => (worn && Object.hasOwn(LIVERIES, worn.id) ? LIVERIES[worn.id] : NO_TEAM);
  // Card colours on a livery: text tokens are solid ink; rules and bars may be translucent.
  const tone = (color) => {
    const ink = inkOn(color);
    const dark = ink === "#000";
    return `--bg:${color};--ink:${ink};--dim:${ink};--pb:${ink};--you:${ink};--mast:${ink};--dns-ink:${ink};--rule:${dark ? "rgba(0,0,0,.22)" : "rgba(255,255,255,.3)"};--dns:${dark ? "rgba(0,0,0,.45)" : "rgba(255,255,255,.5)"};--bar:${dark ? "rgba(0,0,0,.35)" : "rgba(255,255,255,.4)"}`;
  };

  setupTelegram();
  showStatus(COPY.loading);
  load().then(
    (result) => {
      if (result.error) {
        showError(result.error);
        return;
      }
      try {
        render(result.report);
      } catch {
        showError("failed");
      }
    },
    () => showError("failed"),
  );

  function setupTelegram() {
    if (!tg) return;
    const atLeast = (version) => attempt(() => tg.isVersionAtLeast(version)) ?? false;
    attempt(() => tg.ready());
    attempt(() => tg.expand());
    // Vertical story swipes must not close the app.
    if (atLeast("7.7")) attempt(() => tg.disableVerticalSwipes());
    if (atLeast("6.9")) attempt(() => tg.setHeaderColor(CARBON));
    if (atLeast("6.1")) attempt(() => tg.setBackgroundColor(CARBON));
  }

  async function load() {
    // Static preview builds inject a report here instead of calling the API.
    if (window.WRAPPED_FIXTURE) return { report: window.WRAPPED_FIXTURE };
    const initData = tg?.initData ?? "";
    if (!initData) return { error: "unauthorized" };
    try {
      const response = await fetch("/api/wrapped", { headers: { Authorization: `tma ${initData}` } });
      if (response.ok) return { report: await response.json() };
      const body = await response.json().catch(() => null);
      return { error: body?.error ?? "failed" };
    } catch {
      return { error: "failed" };
    }
  }

  // shareMessage arrived in Bot API 8.0 and needs the signed initData.
  function canShare() {
    return Boolean(tg?.initData && attempt(() => tg.isVersionAtLeast("8.0")) && typeof tg.shareMessage === "function");
  }

  /** Prepare the album cover as an inline message and open Telegram's chat picker for it. */
  async function shareCover(link, season) {
    if (link.getAttribute("aria-disabled") === "true") return;
    link.setAttribute("aria-disabled", "true");
    try {
      const response = await fetch(`/api/wrapped/share?season=${encodeURIComponent(season)}`, {
        method: "POST",
        headers: { Authorization: `tma ${tg.initData}` },
      });
      const body = response.ok ? await response.json() : null;
      if (!body?.id) throw new Error("no prepared message");
      tg.shareMessage(body.id);
    } catch {
      attempt(() => tg.showAlert(COPY.share_failed));
    } finally {
      link.removeAttribute("aria-disabled");
    }
  }

  function showStatus(text) {
    app.innerHTML = `<div class="status"><div class="mast"><span>GUENTHER WRAPPED</span></div><p class="msg">${esc(text)}</p></div>`;
  }

  function showError(code) {
    const text =
      { unauthorized: COPY.error_unauthorized, not_a_member: COPY.error_not_member, no_season: COPY.error_no_season }[
        code
      ] ?? COPY.error_failed;
    document.body.className = "";
    app.innerHTML = `<div class="status"><div class="mast"><span>GUENTHER WRAPPED</span></div><p class="msg big">${esc(text)}</p></div>`;
  }

  /** Everything the slides and the sheet need, derived from the report only. */
  function derive(report) {
    const me = report.me;
    if (!me || !report.group) throw new Error("incomplete report");
    const race = me.seat?.kind === "race" ? me.seat : null;
    const timeZone =
      attempt(() => new Intl.DateTimeFormat("en-GB", { timeZone: report.time_zone }).resolvedOptions().timeZone) ??
      "UTC";
    const dayFmt = new Intl.DateTimeFormat("en-GB", { timeZone, day: "2-digit", month: "short" });
    const clockFmt = new Intl.DateTimeFormat("en-GB", {
      timeZone,
      weekday: "short",
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    });

    const members = arr(report.members);
    const memberById = new Map(members.map((m) => [m.user_id, m]));
    const memberLivery = (id) => livery(memberById.get(id)?.livery);
    const done = arr(report.rounds).filter((r) => r.completed);
    const roundByNo = new Map(arr(report.rounds).map((r) => [r.round, r]));

    const champ = report.group.championship ?? {};
    const standings = arr(champ.standings);
    const champRounds = arr(champ.rounds);
    const finishersByRound = new Map(arr(champ.results).map((r) => [r.round, arr(r.finishers)]));
    const finisher = (round, id) => finishersByRound.get(round)?.find((f) => f.user_id === id) ?? null;

    // Championship position after each round, ranked like the server's final standings
    // (`crates/wrapped/src/stats.rs`) but only on results so far: points, then countback on
    // weekend positions (best first; more finishes wins a tie), then name, then user id.
    const countback = (left, right) => {
      for (let i = 0; i < Math.min(left.length, right.length); i++) {
        if (left[i] !== right[i]) return left[i] - right[i];
      }
      return right.length - left.length;
    };
    const byText = (left, right) => (left < right ? -1 : left > right ? 1 : 0);
    const finishes = standings.map(() => []);
    const positions = standings.map(() => []);
    champRounds.forEach((round, i) => {
      standings.forEach((s, k) => {
        const result = finisher(round, s.user_id);
        if (result) finishes[k].push(int(result.position));
      });
      const sorted = finishes.map((list) => [...list].sort((a, b) => a - b));
      standings
        .map((_, k) => k)
        .sort(
          (a, b) =>
            int(standings[b].progression?.[i]) - int(standings[a].progression?.[i]) ||
            countback(sorted[a], sorted[b]) ||
            byText(String(standings[a].name), String(standings[b].name)) ||
            int(standings[a].user_id) - int(standings[b].user_id),
        )
        .forEach((k, p) => {
          positions[k][i] = p + 1;
        });
    });
    const leaders = champRounds.map((_, i) => standings[positions.findIndex((p) => p[i] === 1)]);
    let leadChanges = 0;
    leaders.forEach((leader, i) => {
      if (i > 0 && leader?.user_id !== leaders[i - 1]?.user_id) leadChanges += 1;
    });

    const myStanding = standings.findIndex((s) => s.user_id === me.user_id);
    const myRounds = done.map((r) => ({ round: r, result: finisher(r.round, me.user_id) }));

    return {
      report,
      me,
      race,
      season: int(report.season),
      members,
      memberLivery,
      myLivery: livery(me.livery),
      done,
      roundByNo,
      standings,
      champRounds,
      positions,
      leaders,
      leadChanges,
      myStanding,
      myRounds,
      weekendMessages: myRounds.reduce((sum, r) => sum + int(r.result?.messages), 0),
      reserves: members.filter((m) => m.reserve),
      finisher,
      day: (iso) => attempt(() => dayFmt.format(new Date(Date.parse(iso) - 1))) ?? "",
      clock: (iso) => attempt(() => clockFmt.format(new Date(iso))) ?? "",
      dayOf: (iso) => attempt(() => dayFmt.format(new Date(iso))) ?? "",
    };
  }

  const short = (name) => String(name ?? "").replace(/ Grand Prix$/, "");
  // A round name as a headline: the short name large, "Grand Prix" small beneath it.
  const gpTitle = (name, max) => {
    const head = short(name).toUpperCase();
    const tail = head === String(name ?? "").toUpperCase() ? "" : `<small class="gp">GRAND PRIX</small>`;
    return `<p class="xl pb" style="${fit(head, max)}">${esc(head)}${tail}</p>`;
  };
  const code = (round) => `R${int(round)}`;
  const initial = (name) => (Array.from(String(name ?? "").trim())[0] ?? "?").toUpperCase();

  // HTML fragments ported from the mocks. Keys and values passed to kv() are HTML.
  const num = (n) => `<span data-n="${int(n)}">${fmt(n)}</span>`;
  const kv = (rows) =>
    `<dl class="kv">${rows
      .filter(Boolean)
      .map(([k, v, cls]) => `<dt>${k}</dt><dd class="${cls ?? ""}">${v}</dd>`)
      .join("")}</dl>`;
  // Font size that fits `text` on one line in the container (Noto Sans Mono advance is 0.6em).
  const fit = (text, max) =>
    `font-size:min(${max}px,calc(100cqi / ${(Math.max(1, Array.from(text).length) * 0.6).toFixed(2)}))`;
  // Each word reveals in turn.
  const words = (text) =>
    String(text)
      .split(/\s+/)
      .filter(Boolean)
      .map((w, i) => `<span class="w" style="--i:${i}">${esc(w)}</span>`)
      .join(" ");
  const hd = (title, line) =>
    `<div class="hd"><h2>${title}</h2>${line ? `<p class="quip">${esc(line)}</p>` : ""}</div>`;
  const barRows = (rows, max, lab) =>
    `<div style="--lab:${lab}">${rows
      .map(
        ([k, v], i) =>
          `<div class="br" style="--i:${i}"><span>${k}</span><i style="width:${Math.max(1, (v / Math.max(1, max)) * 100)}%"></i><b>${fmt(v)}</b></div>`,
      )
      .join("")}</div>`;
  // The story caps long lists so a card fits one screen; the timing sheet passes no limit.
  // Returns [item, index] pairs: the first `limit` items plus the caller's when it falls past them.
  const capped = (items, limit, isMe) => {
    const shown = items.slice(0, limit || items.length).map((item, i) => [item, i]);
    const mine = items.findIndex(isMe);
    if (mine >= shown.length) shown.push([items[mine], mine]);
    return { shown, more: items.length - shown.length };
  };
  const moreLine = (more) => (more > 0 ? `<p class="dim">+${fmt(more)} more on the timing sheet</p>` : "");
  const split = (all, total, limit) => {
    const rows =
      limit && all.length > limit
        ? [
            ...all.slice(0, limit - 1),
            { platform: "Other", links: all.slice(limit - 1).reduce((sum, r) => sum + int(r.links), 0) },
          ]
        : all;
    return `<div class="stack">${rows.map((r, i) => `<span style="flex:${int(r.links)};--i:${i}"></span>`).join("")}</div><div class="lg">${rows
      .map(
        (r) =>
          `<div><i></i><span>${esc(r.platform)}</span><span>${Math.round((int(r.links) / Math.max(1, total)) * 100)}%</span><b>${fmt(r.links)}</b></div>`,
      )
      .join("")}</div>`;
  };
  const strip = (items, cls, height) => {
    const max = Math.max(1, ...items.map((x) => x.value));
    return `<div class="strip" style="height:${height}px">${items
      .map(
        (x, i) =>
          `<b class="${cls(x)}" style="height:${(x.value / max) * 100}%;--i:${i}" title="${esc(`${code(x.round)} ${short(x.name)}: ${fmt(x.value)}`)}"></b>`,
      )
      .join("")}</div>`;
  };
  const axis = (ctx, mid = "") =>
    ctx.done.length
      ? `<div class="axis"><span>${code(ctx.done[0].round)}</span>${mid}<span>${code(ctx.done.at(-1).round)}</span></div>`
      : "";
  const tick = (color) => `<i class="tk" style="background:${color}"></i>`;
  const plural = (n, word) => `${fmt(n)} ${word}${n === 1 ? "" : "s"}`;
  const duration = (seconds) => {
    const s = int(seconds);
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const pad = (v) => String(v).padStart(2, "0");
    return h ? `${h}:${pad(m)}:${pad(s % 60)}` : `${m}:${pad(s % 60)}`;
  };
  const pct = (part, whole) => `${Math.round((int(part) / Math.max(1, int(whole))) * 100)}%`;
  const kinds = (seat) =>
    [
      ["Text", seat.kinds?.text],
      ["Photos", seat.kinds?.photos],
      ["Videos", seat.kinds?.videos],
      ["GIFs", seat.kinds?.gifs],
      ["Stickers", seat.kinds?.stickers],
      ["Voice", seat.kinds?.voice],
      ["Video notes", seat.kinds?.video_notes],
      ["Other", seat.kinds?.other],
    ]
      .map(([k, v]) => [k, int(v)])
      .filter(([, v]) => v > 0)
      .sort((a, b) => b[1] - a[1]);

  // One-shot count-up; leaves the final value in place and does nothing under reduced motion.
  // The timer settles the final value even when a webview throttles animation frames.
  const countUp = (root) => {
    if (reduced()) return;
    const delay = 250;
    root.querySelectorAll("[data-n]").forEach((el) => {
      const to = Number(el.dataset.n);
      const t0 = performance.now() + delay;
      const dur = 900;
      el.textContent = "0";
      const step = (t) => {
        const p = Math.max(0, Math.min(1, (t - t0) / dur));
        el.textContent = fmt(Math.round(to * (1 - (1 - p) ** 3)));
        if (p < 1) requestAnimationFrame(step);
      };
      requestAnimationFrame(step);
      setTimeout(
        () => {
          el.textContent = fmt(to);
        },
        delay + dur + 100,
      );
    });
  };

  // WebKitGTK webviews, as in Telegram Desktop on Linux, often lack an H.264 decoder; the server sends them GIFs as WebM.
  const webmOnly =
    attempt(() => !document.createElement("video").canPlayType('video/mp4; codecs="avc1.42E01E"')) ?? false;
  // One request per file, shared by the story and the sheet; resolves to null on any failure.
  const mediaFiles = new Map();
  const mediaFile = (id, season) => {
    if (!mediaFiles.has(id)) {
      const initData = tg?.initData ?? "";
      const video = webmOnly ? "&video=webm" : "";
      const request = initData
        ? fetch(`/api/wrapped/media/${encodeURIComponent(id)}?season=${season}${video}`, {
            headers: { Authorization: `tma ${initData}` },
          })
            .then((response) => (response.ok ? response.blob() : null))
            .then(
              (blob) => (blob ? { url: URL.createObjectURL(blob), video: blob.type.startsWith("video/") } : null),
              () => null,
            )
        : Promise.resolve(null);
      mediaFiles.set(id, request);
    }
    return mediaFiles.get(id);
  };

  const lastFrame = (video) => {
    if (Number.isFinite(video.duration)) video.currentTime = video.duration;
  };
  // Plays once and stops on the last frame; under reduced motion shows only the last frame.
  const playOnce = (video) => {
    if (reduced()) {
      lastFrame(video);
      return;
    }
    video.currentTime = 0;
    video.play()?.catch(() => lastFrame(video));
  };
  // Runs fn once, when el is first at least half on screen; hidden elements, such as the closed sheet, are not
  const whenSeen = (el, fn) => {
    if (!window.IntersectionObserver) {
      fn();
      return;
    }
    const io = new IntersectionObserver(
      (entries) => {
        if (!entries.some((entry) => entry.intersectionRatio >= 0.5)) return;
        io.disconnect();
        fn();
      },
      { threshold: 0.5 },
    );
    io.observe(el);
  };

  // Replaces each [data-media] emoji or label with its file once the file can be shown; otherwise the emoji stays.
  function mountMedia(root, season) {
    root.querySelectorAll("[data-media]").forEach(async (box) => {
      const file = await mediaFile(box.dataset.media, season);
      if (!file) return;
      const el = document.createElement(file.video ? "video" : "img");
      el.className = "media";
      const show = () => {
        const [width, height] = file.video ? [el.videoWidth, el.videoHeight] : [el.naturalWidth, el.naturalHeight];
        if (width && height) box.style.setProperty("--ar", width / height);
        box.replaceChildren(el);
        box.classList.add("shown");
        if (!file.video) return;
        if (reduced()) lastFrame(el);
        else whenSeen(box, () => playOnce(el));
      };
      if (file.video) {
        el.muted = true;
        el.playsInline = true;
        el.preload = "auto";
        el.setAttribute("aria-label", box.dataset.label);
        el.addEventListener("loadeddata", show, { once: true });
      } else {
        el.alt = box.dataset.label;
        el.addEventListener("load", show, { once: true });
      }
      el.src = file.url;
    });
  }

  // ---- Blocks shared by the story and the sheet ----

  function myChampLine(ctx) {
    const s = ctx.standings[ctx.myStanding];
    return s ? `P${ctx.myStanding + 1}, ${fmt(s.points)} pts` : null;
  }

  function standingsTable(ctx, limit) {
    const top = int(ctx.standings[0]?.points);
    const { shown, more } = capped(ctx.standings, limit, (s) => s.user_id === ctx.me.user_id);
    return `<table class="t"><tr><th>Pos</th><th class="l">Name</th><th>Wins</th><th>Pts</th><th>Gap</th></tr>${shown
      .map(
        ([s, i]) =>
          `<tr class="${s.user_id === ctx.me.user_id ? "me" : ""}" style="--i:${i}"><td>${i + 1}</td><td class="l nm" title="${esc(s.name)}">${tick(ctx.memberLivery(s.user_id))}${esc(s.name)}</td><td>${fmt(s.wins)}</td><td>${fmt(s.points)}</td><td>${i ? `-${fmt(top - int(s.points))}` : ""}</td></tr>`,
      )
      .join("")}</table>${moreLine(more)}`;
  }

  function leaderBlock(ctx) {
    if (!ctx.leaders.length) return "";
    const cells = ctx.leaders
      .map((leader, i) => {
        const color = ctx.memberLivery(leader?.user_id);
        const round = ctx.roundByNo.get(ctx.champRounds[i]);
        return `<span style="background:${color};color:${inkOn(color)};--i:${i}" title="${esc(`${code(ctx.champRounds[i])} ${short(round?.name)}: ${leader?.name ?? ""}`)}">${esc(initial(leader?.name))}</span>`;
      })
      .join("");
    return `<h3>Leader after each round</h3><div class="lead" style="--n:${ctx.leaders.length}">${cells}</div><p class="dim">Lead changed ${plural(ctx.leadChanges, "time")}.</p>`;
  }

  function reservesBlock(ctx, limit) {
    if (!ctx.reserves.length) return "";
    const { shown, more } = capped(ctx.reserves, limit, (m) => m.user_id === ctx.me.user_id);
    return `<h3>Reserve drivers</h3>${kv(shown.map(([m]) => [`${tick(livery(m.livery))}${esc(m.name)}`, `${fmt(m.messages)} msgs`]))}${moreLine(more)}`;
  }

  function byMember(ctx, limit) {
    const members = ctx.members.filter((m) => int(m.links) > 0).sort((a, b) => int(b.links) - int(a.links));
    const { shown, more } = capped(members, limit, (m) => m.user_id === ctx.me.user_id);
    const rows = shown.map(([m]) => [
      `${tick(livery(m.livery))}${m.user_id === ctx.me.user_id ? `<span class="you">${esc(m.name)}</span>` : esc(m.name)}`,
      fmt(m.links),
    ]);
    if (!rows.length) return "";
    const half = Math.ceil(rows.length / 2);
    return `<h3>By member</h3><div class="two">${kv(rows.slice(0, half))}${kv(rows.slice(half))}</div>${moreLine(more)}`;
  }

  function mostReshared(ctx) {
    const top = ctx.report.group.links?.most_reshared;
    if (!top?.url) return "";
    const shown = String(top.url).replace(/^https?:\/\//, "");
    return `<h3>Most reshared</h3><p><span class="url">${esc(shown)}</span>, posted ${plural(int(top.shares), "time")}.</p>`;
  }

  function loudestMinute(ctx) {
    const loud = ctx.report.group.loudest_minute;
    if (!loud?.start) return null;
    const when = loud.round
      ? `${code(loud.round)} ${ctx.clock(loud.start)}`
      : `${ctx.dayOf(loud.start)} ${ctx.clock(loud.start)}`;
    return { when, rate: `${fmt(loud.messages)} msgs/min` };
  }

  function groupStrip(ctx, height) {
    const busy = ctx.report.group.busiest_round?.round;
    const quiet = ctx.report.group.quietest_round?.round;
    const items = ctx.done.map((r) => ({ round: r.round, name: r.name, value: int(r.messages) }));
    return `<div>${strip(items, (x) => (x.round === busy ? "pb" : x.round === quiet ? "q" : ""), height)}${axis(ctx)}</div>`;
  }

  function roundKv(label, round, cls) {
    return round ? [label, `${esc(short(round.name))}, ${fmt(round.messages)}`, cls] : null;
  }

  function myStrip(ctx, gpRound, height) {
    const items = ctx.myRounds.map((r) => ({
      round: r.round.round,
      name: r.round.name,
      value: int(r.result?.messages),
    }));
    return `<div>${strip(items, (x) => (x.round === gpRound ? "pb" : x.value ? "" : "z"), height)}${axis(ctx, gpRound ? `<span class="pb">${code(gpRound)}</span>` : "")}</div>`;
  }

  function attendanceGrid(ctx) {
    if (!ctx.myRounds.length) return "";
    return `<div class="att">${ctx.myRounds
      .map(
        (r, i) =>
          `<div class="${r.result ? "" : "dns"}" style="--i:${i}" title="${esc(r.round.name)}"><b>${code(r.round.round)}</b><span>${r.result ? fmt(r.result.messages) : "DNS"}</span></div>`,
      )
      .join("")}</div>`;
  }

  function missedLine(ctx) {
    const missed = ctx.myRounds.filter((r) => !r.result).map((r) => esc(short(r.round.name)));
    return missed.length ? `<p class="dim">DNS: ${missed.join(", ")}.</p>` : "";
  }

  function teammate(ctx) {
    const mate = ctx.race?.teammate ?? {};
    const partner = mate.replies_to ?? mate.replied_by ?? null;
    if (!partner) return null;
    const side = (title, p) => (p ? `<div><h3>${title}</h3>${kv([[esc(p.name), fmt(p.replies)]])}</div>` : "");
    return {
      partner,
      color: ctx.memberLivery(partner.user_id),
      columns: `<div class="two">${side("You reply to", mate.replies_to)}${side("Replies to you", mate.replied_by)}</div>`,
    };
  }

  // Lets mountMedia swap the box for the favourite's file when the server can fetch it.
  const mediaAttrs = (file, label) =>
    file.file_id || file.stored ? ` data-media="${esc(file.id)}" data-label="${esc(label)}"` : "";

  function pitWall(ctx) {
    const seat = ctx.race;
    const sticker = seat?.top_sticker;
    const gif = seat?.top_gif;
    const reacted = seat?.most_reacted;
    // Without a favourite, such as when none reached the minimum uses, the counts still show.
    const stickers = int(seat?.kinds?.stickers);
    const gifs = int(seat?.kinds?.gifs);
    if (!sticker && !gif && !stickers && !gifs && !reacted) return null;
    const rows = [];
    const sent = (label, count) =>
      `<div class="sq">${label}</div><div><p class="xl" style="font-size:40px">${fmt(count)}</p><p class="dim">sent</p></div>`;
    if (sticker) {
      const face = sticker.sticker_emoji
        ? `<div class="sq emoji"${mediaAttrs(sticker, sticker.sticker_emoji)}>${esc(sticker.sticker_emoji)}</div>`
        : `<div class="sq"${mediaAttrs(sticker, "Sticker")}>Sticker</div>`;
      const set = sticker.sticker_set_name ? `<p class="dim">${esc(sticker.sticker_set_name)}</p>` : "";
      rows.push(`${face}<div><p class="xl" style="font-size:40px">×${fmt(sticker.uses)}</p>${set}</div>`);
    } else if (stickers) rows.push(sent(stickers === 1 ? "Sticker" : "Stickers", stickers));
    if (gif)
      rows.push(
        `<div class="sq"${mediaAttrs(gif, "GIF")}>GIF</div><div><p class="xl" style="font-size:40px">×${fmt(gif.uses)}</p></div>`,
      );
    else if (gifs) rows.push(sent(gifs === 1 ? "GIF" : "GIFs", gifs));
    const grid = rows.length ? `<div class="pw">${rows.map((row) => `<div>${row}</div>`).join("")}</div>` : "";
    const most = reacted ? `<div>${kv([["Most reacted", plural(int(reacted.reactions), "reaction")]])}</div>` : "";
    return grid + most;
  }

  // The finale's Pit wall row: each favourite small with its uses, else how many of that kind were sent.
  function pitWallFavs(seat) {
    const fav = (file, label, emoji) =>
      `<span class="fav"><span class="sq${emoji ? " emoji" : ""}"${mediaAttrs(file, label)}>${esc(emoji || label)}</span>×${fmt(file.uses)}</span>`;
    const sent = (count, one, many) =>
      count ? `<span class="fav">${fmt(count)} ${count === 1 ? one : many}</span>` : "";
    const sticker = seat.top_sticker;
    const gif = seat.top_gif;
    return (
      (sticker
        ? fav(sticker, "Sticker", sticker.sticker_emoji)
        : sent(int(seat.kinds?.stickers), "sticker", "stickers")) +
      (gif ? fav(gif, "GIF", null) : sent(int(seat.kinds?.gifs), "GIF", "GIFs"))
    );
  }

  function finale(ctx) {
    const { me, race } = ctx;
    const pos = ctx.myStanding >= 0 ? ctx.standings[ctx.myStanding] : null;
    const place = pos ? `P${ctx.myStanding + 1}` : "";
    const field = ` OF ${ctx.standings.length}`;
    // The small part is 0.45em, so it counts for less of the line's width.
    const placeWidth = ((place.length + field.length * 0.45) * 0.6).toFixed(2);
    const figures = [
      pos ? ["Points", num(pos.points)] : null,
      pos ? ["Weekend wins", num(pos.wins)] : null,
      ["Messages", num(me.messages)],
      ["Rounds attended", `${num(me.attendance?.weekends)}<small>/${fmt(me.attendance?.rounds)}</small>`],
    ].filter(Boolean);
    const gp = race?.grand_prix;
    const mate = teammate(ctx);
    const favs = race ? pitWallFavs(race) : "";
    const highlights = [
      race && me.driver ? ["Driver", `${esc(me.driver.id)}, ${fmt(me.driver.messages)}`] : null,
      gp ? ["Grand Prix", `${esc(short(gp.name))}, ${fmt(gp.messages)} msgs`] : null,
      mate ? ["Teammate", esc(mate.partner.name)] : null,
      favs ? ["Pit wall", favs] : null,
    ].filter(Boolean);
    return `<section class="vd"><p>${words(COPY.finale_title)}</p></section>
      <p class="quip">${esc(COPY.finale_quip)}</p>
      ${pos ? `<p class="xl" style="font-size:min(112px,10dvh,calc(100cqi / ${placeWidth}))">${place}<small>${field}</small></p>` : ""}
      <div class="fx">${figures.map(([k, v]) => `<div><span>${k}</span><b>${v}</b></div>`).join("")}</div>
      ${highlights.length ? kv(highlights) : ""}`;
  }

  function finaleActions() {
    const acts = [
      ["sheet", COPY.finale_sheet_link],
      ["top", COPY.finale_restart],
      canShare() ? ["share", COPY.finale_share] : null,
    ].filter(Boolean);
    return `<p class="acts">${acts.map(([act, label]) => `<a href="#" class="act" data-act="${act}">${esc(label)}</a>`).join("")}</p>`;
  }

  function driverRows(ctx) {
    const { me, race } = ctx;
    const pred = race?.predictions;
    return [
      me.team ? [`Team: ${esc(me.team.name)}`, fmt(me.team.messages)] : null,
      pred
        ? [esc(COPY.predictions_label), `P${fmt(pred.position)} of ${fmt(pred.players)}, ${fmt(pred.points)} pts`]
        : null,
    ].filter(Boolean);
  }

  function driverHead(ctx, size) {
    const d = ctx.me.driver;
    if (!d) return "";
    const style = size ? `font-size:${size}px` : fit(`${d.id} ${fmt(d.messages)}`, 120);
    return `<div class="xrow"><p class="xl" style="${style}">${esc(d.id)}</p><p class="xl" style="${style}">${num(d.messages)}</p></div><div class="xrow"><span>${esc(d.name)}</span><span class="dim">mentions</span></div>`;
  }

  // ---- Story ----

  function storySlides(ctx) {
    const { me, race } = ctx;
    const slides = [];
    // `foot` sits below the scrolling body, so it stays on screen.
    const add = (group, color, html, extra = "", foot = "") => slides.push({ group, color, html, extra, foot });
    const total = int(me.messages);
    const attendance = `${fmt(me.attendance?.weekends)}/${fmt(me.attendance?.rounds)}`;
    const name = String(me.name ?? "");
    const pos = ctx.myStanding >= 0 ? ctx.standings[ctx.myStanding] : null;

    add(
      "opening",
      ctx.myLivery,
      `<div class="gantry" aria-hidden="true">${"<i></i>".repeat(5)}</div>
      <p class="xl" style="${fit(name.toUpperCase(), 140)}">${esc(name.toUpperCase())}</p>
      <p class="xl" style="font-size:28px">${num(total)} MESSAGES</p>
      ${kv([
        me.livery ? ["Livery", esc(me.livery.name)] : null,
        ["Rounds attended", attendance],
        myChampLine(ctx) ? ["Chat championship", myChampLine(ctx)] : null,
        pos ? ["Weekend wins", fmt(pos.wins)] : null,
      ])}
      <p class="hint push">${esc(race ? COPY.cover_hint : COPY.cover_hint_reserve)}</p>`,
      " cover",
    );

    if (race) {
      add(
        "opening",
        null,
        `${hd("Messages", COPY.messages_quip)}
        <p class="xl" style="${fit(fmt(total), 56)}">${num(total)}</p>
        ${barRows(
          kinds(race).map(([k, v]) => [k, v]),
          kinds(race)[0]?.[1] ?? 1,
          "7.5em",
        )}
        ${kv([race.voice_seconds ? ["Voice time", duration(race.voice_seconds)] : null, ["On race weekends", fmt(ctx.weekendMessages)]])}`,
      );

      const gp = race.grand_prix;
      if (gp) {
        const round = ctx.roundByNo.get(gp.round);
        const result = ctx.finisher(gp.round, me.user_id);
        add(
          "personal",
          null,
          `${hd("Your Grand Prix", COPY.grand_prix_quip)}
          ${gpTitle(gp.name, 120)}
          ${kv([
            [
              `Round ${fmt(gp.round)}${round ? `, ${ctx.day(round.weekend_end)}` : ""}`,
              `${fmt(gp.messages)} msgs`,
              "pb",
            ],
            result ? ["Weekend result", `P${fmt(result.position)} of ${fmt(ctx.standings.length)}`] : null,
          ])}
          ${myStrip(ctx, gp.round, 160)}`,
        );
      }

      const full = int(me.attendance?.weekends) >= int(me.attendance?.rounds);
      add(
        "personal",
        null,
        `${hd("Grid attendance", full ? COPY.attendance_quip_full : COPY.attendance_quip_missed)}
        <p class="xl" style="font-size:96px">${num(me.attendance?.weekends)}<small>/${fmt(me.attendance?.rounds)}</small></p>
        ${attendanceGrid(ctx)}
        ${missedLine(ctx)}`,
      );

      const mate = teammate(ctx);
      add(
        "personal",
        mate ? mate.color : null,
        mate
          ? `${hd("Teammate", COPY.teammate_quip)}
            <p class="xl" style="${fit(String(mate.partner.name).toUpperCase(), 120)}">${esc(String(mate.partner.name).toUpperCase())}</p>
            ${mate.columns}`
          : `${hd("Teammate")}<p class="big">${esc(COPY.teammate_none)}</p>`,
      );

      const pit = pitWall(ctx);
      add(
        "personal",
        null,
        pit
          ? `${hd("Pit wall", COPY.pit_wall_quip)}${pit}`
          : `${hd("Pit wall")}<p class="big">${esc(COPY.pit_wall_none)}</p>`,
      );

      const supplier = race.parts_supplier;
      const groupLinks = int(ctx.report.group.links?.links);
      add(
        "supplier",
        null,
        int(supplier?.links) > 0
          ? `${hd("Parts supplier", COPY.parts_supplier_quip)}
            <p class="xl" style="${fit(`${fmt(supplier.links)} LINKS`, 64)}">${num(supplier.links)} LINKS</p>
            ${split(arr(supplier.platforms), supplier.links, 5)}
            ${kv([["Reposts", fmt(supplier.reposts)], groupLinks ? ["Share of chat links", pct(supplier.links, groupLinks)] : null])}`
          : `${hd("Parts supplier")}<p class="big">${esc(COPY.parts_supplier_none)}</p>`,
      );

      const rows = driverRows(ctx);
      add(
        music("driverGroup", me.driver?.id) ?? "supplier",
        me.livery ? ctx.myLivery : null,
        me.driver
          ? `${hd("Your driver", COPY.driver_quip)}${driverHead(ctx)}${rows.length ? kv(rows) : ""}`
          : `${hd("Your driver")}<p class="big">${esc(COPY.driver_none)}</p>${rows.length ? kv(rows) : ""}`,
      );
    } else {
      const team = me.livery ? ["Livery", `${tick(ctx.myLivery)}${esc(me.livery.name)}`] : null;
      add(
        "personal",
        null,
        `${hd(esc(COPY.reserve_title), COPY.reserve_quip)}
        <p class="xl" style="${fit(`${fmt(total)} MSGS`, 96)}">${num(total)}<small> MSGS</small></p>
        ${kv([["Rounds attended", attendance], team])}`,
      );
    }

    if (ctx.standings.length) {
      add(
        "group",
        null,
        `${hd("Chat Constructors' Championship", COPY.championship_quip)}
        ${standingsTable(ctx, 6)}
        ${leaderBlock(ctx)}
        ${reservesBlock(ctx, 3)}`,
      );
    }

    if (race && ctx.done.length) {
      const loud = loudestMinute(ctx);
      add(
        "group",
        null,
        `${hd("Messages per round", COPY.messages_per_round_quip)}
        <p class="xl" style="${fit(fmt(ctx.report.group.messages), 56)}">${num(ctx.report.group.messages)}</p>
        ${groupStrip(ctx, 200)}
        ${kv([
          roundKv("Busiest", ctx.report.group.busiest_round, "pb"),
          roundKv("Quietest", ctx.report.group.quietest_round),
          loud ? ["Loudest minute", loud.when] : null,
          loud ? ["", loud.rate] : null,
        ])}`,
      );
    }

    const links = ctx.report.group.links;
    if (race && int(links?.links) > 0) {
      add(
        "group",
        null,
        `${hd("Link economy", COPY.link_economy_quip)}
        <p class="xl" style="${fit(`${fmt(links.links)} LINKS`, 64)}">${num(links.links)} LINKS</p>
        ${split(arr(links.platforms), links.links, 5)}
        ${byMember(ctx, 6)}
        ${mostReshared(ctx)}`,
      );
    }

    // Written by the LLM from the caller's stats; shown as text only, never parsed for numbers.
    const verdict = String(ctx.report.verdict ?? "").trim();
    if (verdict)
      add("finale", null, `${hd(esc(COPY.verdict_title))}<section class="vd"><p>${words(verdict)}</p></section>`);
    add("finale", ctx.myLivery, finale(ctx), " finale", finaleActions());
    return slides;
  }

  // ---- Timing sheet ----

  function sheetHtml(ctx, withBackLink) {
    const { me, race } = ctx;
    const name = String(me.name ?? "").toUpperCase();
    const pos = ctx.myStanding >= 0 ? ctx.standings[ctx.myStanding] : null;
    const figures = [
      me.livery ? ["Livery", esc(me.livery.name)] : null,
      ["Messages", num(me.messages)],
      ["Rounds", `${num(me.attendance?.weekends)}/${fmt(me.attendance?.rounds)}`],
      pos ? ["Position", `P${ctx.myStanding + 1}`] : null,
      pos ? ["Points", num(pos.points)] : null,
      pos ? ["Wins", num(pos.wins)] : null,
    ].filter(Boolean);
    const sec = (html) => (html ? `<section class="anim rvc">${html}</section>` : "");
    const band = (...sections) => {
      const parts = sections.filter(Boolean);
      return parts.length ? `<div class="band cols2">${parts.join("")}</div>` : "";
    };
    const title = withBackLink
      ? `<button type="button" class="textbtn mt" data-act="story">← <span class="g">GUENTHER </span>WRAPPED ${ctx.season}</button>`
      : `<span class="mt"><span class="g">GUENTHER </span>WRAPPED ${ctx.season}</span>`;

    let out = `<div class="band anim">
      <div class="mast">${title}<span>${esc(COPY.sheet_title)}</span></div>
      <div class="music-slot"></div>
      <div class="head rvc"><div class="whobox"><p class="xl who" style="${fit(name, 128).replace("100cqi", "(100cqi - 26px)")}">${esc(name)}</p></div>
      <div class="kf" style="--kf:${figures.length}">${figures.map(([k, v]) => `<div><small>${k}</small><b>${v}</b></div>`).join("")}</div></div>
    </div>`;

    if (race) {
      const gp = race.grand_prix;
      const kindRows = kinds(race);
      const messages = sec(
        `<h2>Messages</h2><p class="xl" style="${fit(fmt(me.messages), 48)}">${num(me.messages)}</p>${barRows(kindRows, kindRows[0]?.[1] ?? 1, "8em")}${kv(
          [
            race.voice_seconds ? ["Voice time", duration(race.voice_seconds)] : null,
            ["On race weekends", fmt(ctx.weekendMessages)],
          ],
        )}`,
      );
      let gpHtml = "";
      if (gp) {
        const round = ctx.roundByNo.get(gp.round);
        const result = ctx.finisher(gp.round, me.user_id);
        gpHtml = sec(
          `<h2>Your Grand Prix</h2>${gpTitle(gp.name, 64)}${kv([
            [
              `Round ${fmt(gp.round)}${round ? `, ${ctx.day(round.weekend_end)}` : ""}`,
              `${fmt(gp.messages)} msgs`,
              "pb",
            ],
            result ? ["Weekend result", `P${fmt(result.position)} of ${fmt(ctx.standings.length)}`] : null,
          ])}${myStrip(ctx, gp.round, 130)}`,
        );
      }
      out += band(messages, gpHtml);

      const gpMax = Math.max(1, ...ctx.myRounds.map((r) => int(r.result?.messages)));
      const rbr = ctx.myRounds.length
        ? sec(
            `<h2>Round by round</h2><div class="scroll"><table class="t"><tr><th>Rd</th><th class="l">Grand Prix</th><th class="l">Msgs</th><th>Wknd</th><th>Pts</th><th>Champ</th></tr>${ctx.myRounds
              .map((r, i) => {
                const res = r.result;
                const v = int(res?.messages);
                const ci = ctx.champRounds.indexOf(r.round.round);
                const champPos = ci >= 0 && ctx.myStanding >= 0 ? ctx.positions[ctx.myStanding][ci] : null;
                return `<tr style="--i:${i}"><td>${fmt(r.round.round)}</td><td class="l wr">${esc(short(r.round.name))}</td><td class="l cell ${r.round.round === gp?.round ? "pb" : ""}">${
                  res
                    ? `<i style="width:${(v / gpMax) * 80}%"></i><span>${fmt(v)}</span>`
                    : `<span class="dns">DNS</span>`
                }</td><td>${res ? `P${fmt(res.position)}` : ""}</td><td>${fmt(res?.points)}</td><td>${champPos ? `P${champPos}` : ""}</td></tr>`;
              })
              .join("")}</table></div>`,
          )
        : "";
      const full = int(me.attendance?.weekends) >= int(me.attendance?.rounds);
      const att = sec(
        `<h2>Grid attendance</h2><p class="xl" style="font-size:56px">${num(me.attendance?.weekends)}<small>/${fmt(me.attendance?.rounds)}</small></p>${attendanceGrid(ctx)}${
          full ? "" : missedLine(ctx)
        }`,
      );
      const mate = teammate(ctx);
      const mateHtml = sec(
        mate
          ? `<h2>Teammate</h2><p class="xl" style="${fit(String(mate.partner.name).toUpperCase(), 40)}">${esc(String(mate.partner.name).toUpperCase())}</p>${mate.columns}`
          : `<h2>Teammate</h2><p>${esc(COPY.teammate_none)}</p>`,
      );
      const pit = pitWall(ctx);
      const pitHtml = sec(pit ? `<h2>Pit wall</h2>${pit}` : `<h2>Pit wall</h2><p>${esc(COPY.pit_wall_none)}</p>`);
      out += `<div class="band cols2">${rbr}<div class="col">${att}${mateHtml}${pitHtml}</div></div>`;

      const supplier = race.parts_supplier;
      const groupLinks = int(ctx.report.group.links?.links);
      const linksHtml = sec(
        int(supplier?.links) > 0
          ? `<h2>Parts supplier</h2><p class="xl" style="${fit(`${fmt(supplier.links)} LINKS`, 48)}">${num(supplier.links)} LINKS</p>${split(arr(supplier.platforms), supplier.links)}${kv(
              [
                ["Reposts", fmt(supplier.reposts)],
                groupLinks ? ["Share of chat links", pct(supplier.links, groupLinks)] : null,
              ],
            )}`
          : `<h2>Parts supplier</h2><p>${esc(COPY.parts_supplier_none)}</p>`,
      );
      const rows = driverRows(ctx);
      const driverHtml = sec(
        `<h2>Your driver</h2>${me.driver ? driverHead(ctx, 48) : `<p>${esc(COPY.driver_none)}</p>`}${rows.length ? kv(rows) : ""}`,
      );
      out += band(linksHtml, driverHtml);
    } else {
      out += band(
        sec(
          `<h2>${esc(COPY.reserve_title)}</h2><p class="xl" style="${fit(`${fmt(me.messages)} MSGS`, 48)}">${num(me.messages)}<small> MSGS</small></p>${kv(
            [
              ["Rounds attended", `${fmt(me.attendance?.weekends)}/${fmt(me.attendance?.rounds)}`],
              me.livery ? ["Livery", `${tick(ctx.myLivery)}${esc(me.livery.name)}`] : null,
            ],
          )}`,
        ),
      );
    }

    if (ctx.standings.length) {
      out += `<div class="band"><section class="anim rvc">
        <h2>Chat Constructors' Championship</h2>
        ${chartTitle(ctx)}
        <div class="fig"><svg aria-label="Championship position by round"></svg></div>
        <div class="cols2"><div>${standingsTable(ctx)}</div><div style="display:flex;flex-direction:column;gap:12px">${leaderBlock(ctx)}${reservesBlock(ctx)}</div></div>
      </section></div>`;

      out += `<div class="band"><section class="anim rvc">
        <h2>Results by round</h2>
        <div class="scroll"><table class="t mx"><tr><th>Name</th>${ctx.done
          .map((r) => `<th title="${esc(r.name)}">${code(r.round)}</th>`)
          .join("")}<th>Pts</th></tr>${ctx.standings
          .map(
            (s, j) =>
              `<tr style="--i:${j}" class="${s.user_id === me.user_id ? "me" : ""}"><td class="nm" title="${esc(s.name)}">${tick(ctx.memberLivery(s.user_id))}${esc(s.name)}</td>${ctx.done
                .map((r) => {
                  const f = ctx.finisher(r.round, s.user_id);
                  return f
                    ? `<td class="${f.position === 1 ? "w" : ""}">${fmt(f.position)}</td>`
                    : `<td class="dns">-</td>`;
                })
                .join("")}<td><b>${fmt(s.points)}</b></td></tr>`,
          )
          .join("")}</table></div>
        <p class="dim">${esc(COPY.results_legend)}</p>
      </section></div>`;
    }

    const loud = loudestMinute(ctx);
    const mpr = ctx.done.length
      ? sec(
          `<h2>Messages per round</h2><p class="xl" style="${fit(fmt(ctx.report.group.messages), 48)}">${num(ctx.report.group.messages)}</p>${groupStrip(ctx, 160)}${kv(
            [
              roundKv("Busiest", ctx.report.group.busiest_round, "pb"),
              roundKv("Quietest", ctx.report.group.quietest_round),
              loud ? ["Loudest minute", `${loud.when}, ${loud.rate}`] : null,
            ],
          )}`,
        )
      : "";
    const links = ctx.report.group.links;
    const le =
      int(links?.links) > 0
        ? sec(
            `<h2>Link economy</h2><p class="xl" style="${fit(`${fmt(links.links)} LINKS`, 48)}">${num(links.links)} LINKS</p>${split(arr(links.platforms), links.links)}${byMember(ctx)}${mostReshared(ctx)}`,
          )
        : "";
    out += band(mpr, le);
    return out;
  }

  function chartTitle(ctx) {
    const [first, second] = ctx.standings;
    if (!first) return "";
    let line = second
      ? `${esc(first.name)} won by ${plural(int(first.points) - int(second.points), "point")}.`
      : `${esc(first.name)} leads.`;
    if (ctx.myStanding >= 0 && ctx.champRounds.length) {
      const mine = ctx.positions[ctx.myStanding];
      const last = mine.length - 1;
      let since = last;
      while (since > 0 && mine[since - 1] === mine[last]) since -= 1;
      const round = ctx.roundByNo.get(ctx.champRounds[since]);
      line += ` You held P${mine[last]} from ${round?.name ? `the ${esc(round.name)}` : code(ctx.champRounds[since])}.`;
    }
    return `<h3>${line}</h3>`;
  }

  function drawLapChart(ctx, fig) {
    const svg = fig.querySelector("svg");
    const W = fig.clientWidth;
    const H = fig.clientHeight;
    const n = ctx.champRounds.length;
    const people = ctx.standings.length;
    if (!W || !H || !n) return;
    const narrow = W < 560;
    const ml = 28;
    const mr = narrow ? 84 : 120;
    const mt = 12;
    const mb = 24;
    const iw = W - ml - mr;
    const ih = H - mt - mb;
    const x = (i) => ml + (n > 1 ? (i * iw) / (n - 1) : iw / 2);
    const y = (p) => mt + (people > 1 ? ((p - 1) * ih) / (people - 1) : ih / 2);
    const clip = (s, max) =>
      Array.from(s).length > max
        ? `${Array.from(s)
            .slice(0, max - 1)
            .join("")}…`
        : s;
    let s = "";
    for (let p = 1; p <= people; p++) {
      s += `<text x="0" y="${y(p) + 4}" fill="var(--dim)">P${p}</text><line x1="${ml}" x2="${W - mr}" y1="${y(p)}" y2="${y(p)}" stroke="var(--rule)"/>`;
    }
    ctx.champRounds.forEach((round, i) => {
      if (narrow && i % 3) return;
      s += `<text x="${x(i)}" y="${H - 4}" text-anchor="middle" fill="var(--dim)">${code(round)}</text>`;
    });
    // The caller's line is drawn last so it sits on top.
    const order = ctx.standings.map((_, k) => k).sort((a, b) => (a === ctx.myStanding) - (b === ctx.myStanding));
    for (const k of order) {
      const st = ctx.standings[k];
      const me = k === ctx.myStanding;
      const color = ctx.memberLivery(st.user_id);
      const points = ctx.positions[k].map((p, i) => `${x(i)},${y(p)}`).join(" ");
      const label = narrow ? clip(String(st.name), 10) : `${clip(String(st.name), 12)} ${fmt(st.points)}`;
      s += `<polyline class="ln" pathLength="1" style="--i:${k}" fill="none" stroke="${color}" stroke-width="${me ? 4 : 2}" stroke-opacity="${me ? 1 : 0.85}" stroke-linejoin="round" points="${points}"/>`;
      s += `<text class="lb" x="${W - mr + 8}" y="${y(ctx.positions[k][n - 1]) + 4}" fill="${color}" font-weight="${me ? 700 : 400}">${esc(label)}</text>`;
    }
    svg.innerHTML = s;
  }

  // ---- Wiring ----

  function render(report) {
    const ctx = derive(report);
    const slides = storySlides(ctx);
    const backButton = tg && tg.initData && attempt(() => tg.isVersionAtLeast("6.1")) ? tg.BackButton : null;
    const count = slides.length;
    const mast = (i) =>
      `<div class="mast"><span class="mt"><span class="g">GUENTHER </span>WRAPPED ${ctx.season}</span><span class="mr"><button type="button" class="textbtn" data-act="sheet">${esc(COPY.sheet_button)}</button><span>${i + 1}/${count}</span></span></div>`;

    app.innerHTML = `<div class="wrap">
        <div class="seg">${slides.map(() => "<i></i>").join("")}</div>
        <div class="deck" tabindex="0" aria-label="Wrapped cards, swipe up for next">${slides
          .map(
            (sl, i) =>
              `<section class="s anim${sl.color ? " tone" : ""}${sl.extra}" data-group="${sl.group}" style="${sl.color ? tone(sl.color) : ""}">${mast(i)}<div class="body rvc">${sl.html}</div>${sl.foot}</section>`,
          )
          .join("")}</div>
      </div>
      <div class="sheet" hidden>${sheetHtml(ctx, !backButton)}</div>`;
    // On :root so --you (defined there as var(--team)) follows the livery too.
    document.documentElement.style.setProperty("--team", ctx.myLivery);
    document.body.className = "story-mode";

    const wrap = app.querySelector(".wrap");
    const deck = app.querySelector(".deck");
    const sheet = app.querySelector(".sheet");
    const segs = [...app.querySelector(".seg").children];
    const secs = [...deck.children];
    let idx = 0;
    let started = false;
    let inSheet = false;
    const toggle = musicToggle();
    if (toggle) document.body.append(toggle);

    // A slide replays its entrance when reached again after leaving its neighbours.
    const paint = () => {
      if (idx !== 0) endLights();
      segs.forEach((e, i) => e.classList.toggle("on", i <= idx));
      wrap.style.setProperty("--seg-ink", slides[idx].color ? inkOn(slides[idx].color) : "#fff");
      secs.forEach((el, j) => {
        if (j === idx && !el.classList.contains("in")) {
          el.classList.add("in");
          countUp(el);
        } else if (Math.abs(j - idx) > 1) el.classList.remove("in");
      });
      if (!inSheet) music("setGroup", slides[idx].group);
    };
    const go = (i) => {
      idx = Math.max(0, Math.min(count - 1, i));
      deck.scrollTo({ top: idx * deck.clientHeight });
      paint();
    };
    // First tap or key anywhere is the user gesture that may start music.
    const begin = () => {
      if (started) return;
      started = true;
      music("start");
    };

    // Lights-out start: the first tap on the cover lights the gantry in time with the
    // broadcast start-lights clip, holds in silence, then puts the lights out and starts
    // the story. Tapping again, a key or a swipe skips it. Reduced motion goes straight
    // to the story.
    const lights = [...secs[0].querySelectorAll(".gantry i")];
    const soundFile = startLightsSound();
    let raced = false;
    let lightsRun = null;
    const endLights = () => {
      if (!lightsRun) return;
      lightsRun.cancel();
      lightsRun = null;
    };
    const startLights = () => {
      raced = true;
      if (reduced()) {
        go(1);
        return;
      }
      lightsRun = runLights(lights, soundFile, () => {
        lightsRun = null;
        go(1);
      });
    };
    // Next from the cover: start the lights, or skip them while they run.
    const leaveCover = () => {
      if (lightsRun) {
        endLights();
        go(1);
      } else if (!raced) startLights();
      else go(1);
    };

    const openSheet = () => {
      endLights();
      inSheet = true;
      wrap.hidden = true;
      sheet.hidden = false;
      document.body.className = "sheet-mode";
      window.scrollTo(0, 0);
      if (toggle) sheet.querySelector(".music-slot")?.append(toggle);
      music("setGroup", "finale");
      if (backButton) attempt(() => backButton.show());
    };
    const closeSheet = () => {
      inSheet = false;
      sheet.hidden = true;
      wrap.hidden = false;
      document.body.className = "story-mode";
      if (toggle) document.body.append(toggle);
      deck.scrollTo({ top: idx * deck.clientHeight, behavior: "instant" });
      if (backButton) attempt(() => backButton.hide());
      paint();
      deck.focus({ preventScroll: true });
    };
    if (backButton) attempt(() => backButton.onClick(closeSheet));

    deck.addEventListener(
      "scroll",
      () => {
        const i = Math.round(deck.scrollTop / Math.max(1, deck.clientHeight));
        if (i !== idx && i >= 0 && i < count) {
          idx = i;
          paint();
        }
      },
      { passive: true },
    );
    deck.addEventListener("click", (e) => {
      begin();
      const act = e.target.closest("[data-act]");
      if (act) {
        e.preventDefault();
        if (act.dataset.act === "sheet") openSheet();
        else if (act.dataset.act === "share") shareCover(act, ctx.season);
        else go(0);
        return;
      }
      if (e.target.closest("a, button")) return;
      if (idx === 0) {
        leaveCover();
        return;
      }
      const box = deck.getBoundingClientRect();
      go(idx + (e.clientX - box.left < box.width / 3 ? -1 : 1));
    });
    sheet.addEventListener("click", (e) => {
      if (e.target.closest('[data-act="story"]')) closeSheet();
    });
    document.addEventListener("keydown", (e) => {
      if (inSheet) {
        if (e.key === "Escape") closeSheet();
        return;
      }
      if (e.target.closest?.("button, a")) return;
      if (["ArrowDown", "ArrowRight", "PageDown", " "].includes(e.key)) {
        e.preventDefault();
        begin();
        if (idx === 0) leaveCover();
        else go(idx + 1);
      }
      if (["ArrowUp", "ArrowLeft", "PageUp"].includes(e.key)) {
        e.preventDefault();
        begin();
        go(idx - 1);
      }
    });

    const fig = sheet.querySelector(".fig");
    if (fig) {
      const draw = () => drawLapChart(ctx, fig);
      if (window.ResizeObserver) new ResizeObserver(draw).observe(fig);
      else window.addEventListener("resize", draw);
    }
    const io = window.IntersectionObserver
      ? new IntersectionObserver(
          (entries) =>
            entries.forEach((entry) => {
              if (!entry.isIntersecting) return;
              entry.target.classList.add("in");
              countUp(entry.target);
              io.unobserve(entry.target);
            }),
          { threshold: 0.15 },
        )
      : null;
    sheet.querySelectorAll(".anim").forEach((el) => (io ? io.observe(el) : el.classList.add("in")));

    mountMedia(app, ctx.season);
    deck.focus({ preventScroll: true });
    paint();
  }

  /** The start-lights clip's encoded bytes, fetched early so the tap plays it at once. */
  function startLightsSound() {
    if (reduced()) return null;
    return fetch(START_LIGHTS_SOUND)
      .then((response) => (response.ok ? response.arrayBuffer() : null))
      .catch(() => null);
  }

  /**
   * Runs the gantry lights in time with `soundFile`, ducking the music until lights out or
   * cancellation. Drives the lights from the AudioContext clock once playback starts, and
   * falls back to the wall clock when music is off, audio is unavailable, or startup stalls.
   */
  function runLights(lights, soundFile, onDone) {
    const cues = LIGHTS_AT_MS.slice(0, lights.length);
    const outMs = (cues.at(-1) ?? 0) + LIGHTS_HOLD_MS + Math.random() * LIGHTS_HOLD_JITTER_MS;
    let stopped = false;
    let started = false;
    let ducked = false;
    let audio = null;
    let wallStart = 0;
    let wallOffset = 0;
    let lit = 0;
    let raf = 0;
    let fallbackTimer = 0;
    let outTimer = 0;

    const elapsedMs = () => {
      if (audio?.startAt != null) {
        const currentTime = audio.context.currentTime;
        const now = performance.now();
        if (currentTime > audio.lastTime) {
          audio.lastTime = currentTime;
          audio.lastWall = now;
        } else if (now - audio.lastWall > AUDIO_STALL_MS) {
          // Stop audio so a stalled device cannot play delayed tones out of sync later.
          stopAudio();
          return wallOffset;
        }
        return Math.max(0, (currentTime - audio.startAt) * 1000);
      }
      return wallOffset + (performance.now() - wallStart);
    };

    const stopAudio = () => {
      window.removeEventListener("wrapped-music", onMusic);
      if (ducked) {
        ducked = false;
        music("duck", false);
      }
      if (!audio) return;
      const current = audio;
      audio = null;
      if (started && current.startAt != null) {
        wallOffset = Math.max(0, (current.context.currentTime - current.startAt) * 1000);
        wallStart = performance.now();
      }
      attempt(() => current.source?.stop());
      setTimeout(() => void current.context.close().catch(() => {}), 200);
    };

    const cancel = () => {
      if (stopped) return;
      stopped = true;
      cancelAnimationFrame(raf);
      clearTimeout(fallbackTimer);
      clearTimeout(outTimer);
      lights.forEach((el) => el.classList.remove("on"));
      stopAudio();
    };

    const finish = () => {
      if (stopped) return;
      cancel();
      onDone();
    };

    const step = () => {
      if (stopped) return false;
      const elapsed = elapsedMs();
      while (lit < cues.length && elapsed >= cues[lit]) {
        lights[lit].classList.add("on");
        lit += 1;
      }
      if (elapsed >= outMs) {
        finish();
        return true;
      }
      return false;
    };

    const tick = () => {
      if (!step() && !stopped) raf = requestAnimationFrame(tick);
    };

    const scheduleOut = (delay) => {
      clearTimeout(outTimer);
      outTimer = setTimeout(() => {
        if (!step() && !stopped) scheduleOut(Math.max(50, outMs - elapsedMs() + 50));
      }, delay);
    };

    const beginClock = () => {
      if (stopped || started) return;
      started = true;
      wallStart = performance.now();
      // Backup check completes the sequence even if a backgrounded webview throttles rAF.
      scheduleOut(outMs + 100);
      tick();
    };

    // Turning the music off mutes the start lights too, while the lights finish silently.
    const onMusic = (e) => {
      if (e.detail?.state !== "off") return;
      stopAudio();
      if (!stopped && !started) {
        clearTimeout(fallbackTimer);
        beginClock();
      }
    };

    const startAudio = () => {
      if (attempt(() => window.Music?.state) === "off" || !soundFile) return false;
      const Context = window.AudioContext ?? window.webkitAudioContext;
      const context = Context ? attempt(() => new Context()) : null;
      if (!context) return false;
      const resumed = context.resume();
      const out = context.createGain();
      out.gain.value = RACE_VOLUME;
      out.connect(context.destination);
      audio = { context, source: null, startAt: null, lastTime: 0, lastWall: 0 };
      window.addEventListener("wrapped-music", onMusic);
      ducked = true;
      music("duck", true);
      fallbackTimer = setTimeout(() => {
        if (!stopped && !started) {
          stopAudio();
          beginClock();
        }
      }, AUDIO_WAIT_MS);
      const fail = () => {
        if (stopped || started) return;
        clearTimeout(fallbackTimer);
        stopAudio();
        beginClock();
      };
      const decoded = Promise.resolve(soundFile).then((bytes) =>
        bytes && !stopped && !started && audio ? context.decodeAudioData(bytes) : null,
      );
      Promise.all([decoded, resumed])
        .then(([buffer]) => {
          if (stopped || started || !buffer || !audio || context.state !== "running") {
            fail();
            return;
          }
          clearTimeout(fallbackTimer);
          const source = context.createBufferSource();
          source.buffer = buffer;
          source.connect(out);
          const startAt = context.currentTime;
          source.start(startAt);
          audio.source = source;
          audio.startAt = startAt;
          audio.lastTime = startAt;
          audio.lastWall = performance.now();
          beginClock();
        })
        .catch(fail);
      return true;
    };

    if (!startAudio()) beginClock();
    return { cancel };
  }

  /**
   * The music control: a fixed-size toggle and the playing track. Its size never changes
   * with the music state, so toggling never moves anything. Returns `null` without music.js.
   */
  function musicToggle() {
    if (!window.Music) return null;
    const box = document.createElement("div");
    box.className = "music";
    box.innerHTML = `<button type="button" aria-pressed="false"></button><p class="tune"><a target="_blank" rel="noopener"></a><small><span></span><img src="/wrapped/deezer.svg" alt="Deezer" width="58" height="16"></small></p>`;
    const button = box.querySelector("button");
    const title = box.querySelector("a");
    const byline = box.querySelector("small");
    const artist = byline.querySelector("span");
    const show = ({ state, track }) => {
      button.textContent =
        state === "on" ? COPY.music_on : state === "unavailable" ? COPY.music_unavailable : COPY.music_off;
      button.setAttribute("aria-pressed", String(state === "on"));
      button.disabled = state === "unavailable";
      const shown = state !== "unavailable" && track;
      title.textContent = shown ? track.title : state === "unavailable" ? COPY.music_unavailable_note : "";
      artist.textContent = shown ? track.artist : "";
      byline.hidden = !shown;
      if (shown && track.link) title.href = track.link;
      else title.removeAttribute("href");
    };
    button.addEventListener("click", () => music("toggle"));
    title.addEventListener("click", (e) => {
      if (!title.href || !tg?.openLink) return;
      e.preventDefault();
      attempt(() => tg.openLink(title.href));
    });
    window.addEventListener("wrapped-music", (e) => attempt(() => show(e.detail)));
    show({ state: attempt(() => window.Music.state) ?? "off", track: attempt(() => window.Music.track) ?? null });
    document.documentElement.classList.add("has-music");
    return box;
  }
})();
