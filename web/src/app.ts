import init, { Client, Clock, type Session, findCode, isValidCode } from "../client/pkg/nativecast_web.js";
import { Connection, type Path } from "./connection.ts";
import { AudioPlayer, Speaker, now } from "./player.ts";
import { type Stats, View } from "./view.ts";

/** The elements of index.html that are more than plain ones. */
interface Elements {
  join: HTMLFormElement;
  code: HTMLInputElement;
  name: HTMLInputElement;
  volume: HTMLInputElement;
  "app-first": HTMLInputElement;
}

function $<K extends keyof Elements>(id: K): Elements[K];
function $(id: string): HTMLElement;
function $(id: string): HTMLElement {
  const element = document.getElementById(id);
  if (!element) throw new Error(`#${id} fehlt in index.html`);
  return element;
}

const RETRY = 3000;
const OWN_RELAY_TIMEOUT = 4000;
const PING_TIMEOUT = 3000;
/** Hosts answer sooner than that, unless they have to ask somebody. */
const ANSWER_TIME = 1500;
/** Skip ahead if the stream lags by more than this (ms) for no reason … */
const MAX_LAG = 500;
/** … which is the case after so many seconds without late packets, at first. */
const CALM = 4;

const REASONS = {
  offline: ["Der Stream ist gerade offline", "Es geht von selbst los, sobald er startet."],
  ended: ["Der Stream wurde beendet", "Es geht von selbst weiter, wenn er wieder startet."],
  unreachable: ["Der Streamer ist nicht erreichbar", "Läuft nativecast dort? Ich versuche es weiter."],
  unknown: ["Der Streamer ist nicht zu finden", "Läuft nativecast dort, und stimmt der Link? Ich versuche es weiter."],
  lost: ["Verbindung verloren", "Ich verbinde neu."],
  paused: ["Du darfst hier gerade nicht zuschauen", "Es geht von selbst los, sobald du es wieder darfst."],
  denied: ["Dieser Link ist nicht mehr gültig", "Lass dir einen neuen schicken."],
  invalid: ["Dieser Link ist unvollständig", "Lass ihn dir noch einmal schicken."],
  outdated: ["Der Streamer nutzt eine ältere Version", "Zum Zuschauen im Browser braucht er eine neuere von nativecast."],
  network: ["Keine Verbindung zum Netzwerk", "Ich versuche es weiter."],
  unsupported: ["Dieser Browser kann den Stream nicht abspielen", "Nimm eine aktuelle Version von Chrome, Edge, Firefox oder Safari."],
  unloaded: ["Die Seite konnte nicht vollständig laden", "Prüfe deine Internetverbindung."],
  insecure: ["Diese Seite braucht HTTPS", "Ohne verschlüsselte Verbindung sperrt der Browser das Abspielen von Video."],
} satisfies Record<string, [text: string, hint: string]>;
type Reason = keyof typeof REASONS;

declare global {
  interface Window {
    /** For looking into problems from the browser's console. */
    nativecast?: Record<string, unknown>;
  }
}

const NOTICES = {
  silent: "Dein Browser kann den Ton nicht abspielen. Aktualisiere ihn oder nimm einen anderen. ",
  blocked: "Dein Browser oder ein VPN sperrt direkte Verbindungen (WebRTC). Der Stream nimmt deshalb einen Umweg. ",
  relay: "Das Bild kommt über ein langsames öffentliches Relay und ist deshalb unscharf. In einem anderen Netz oder mit der nativecast-App klappt es meist besser. ",
  many: "Dein Gerät kann nicht alle Bilder gleichzeitig abspielen. Unten kannst du zwischen ihnen wechseln. ",
};
const PATHS: Record<Path, string> = {
  direct: "direkt",
  "own-relay": "über eigenes Relay",
  relay: "über öffentliches Relay",
};
const FINAL: Reason[] = ["denied", "invalid", "outdated", "unsupported", "unloaded", "insecure"];

// Everything after /t/ or #, so the code can also be kept from the server.
function codeFrom(text: string): string | null {
  const [code] = text.match(/nc1[a-z2-7]{20,}|\b[a-z2-7]{4}(-[a-z2-7]{4}){2}\b/i) ?? [];
  // Typed by hand, maybe without hyphens.
  const typed = text.replace(/[\s-]/g, "");
  return code ?? (/^[a-z2-7]{12}$/i.test(typed) ? typed : null);
}

function load(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function save(key: string, value: string): void {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Not allowed in some private windows.
  }
}

function say(text: string | null, hint = "", { busy = false, retry = false } = {}): void {
  $("message").hidden = !text;
  $("text").textContent = text ?? "";
  $("hint").textContent = hint;
  $("spinner").hidden = !busy;
  $("retry").hidden = !retry;
}

/** Shows a notice above the picture until it is dismissed. */
function tell(text: string): void {
  $("notice-text").textContent = text;
  $("notice").hidden = !text || dismissed;
}

/** Nobody has to enter a name. The number tells guests apart. */
function guest(): string {
  const name = `Gast ${100 + Math.floor(Math.random() * 900)}`;
  save("name", name);
  return name;
}

let viewer = load("name")?.trim() || guest();
/** Tells the host about a new name while connected. */
let rename: ((name: string) => void) | null = null;

function setUpName(): void {
  const input = $("name");
  input.value = viewer;
  input.onfocus = () => input.select();
  input.onchange = () => {
    viewer = input.value.trim() || guest();
    input.value = viewer;
    save("name", viewer);
    rename?.(viewer);
  };
  input.onkeydown = (e) => {
    if (e.key === "Escape") input.value = viewer;
    if (e.key === "Escape" || e.key === "Enter") input.blur();
  };
}

/** Whether the program takes over. */
let away = false;
/** Ends the stream here for that. */
let pause: (() => void) | null = null;

function openApp(code: string): void {
  // The browser asks before it does that.
  away = true;
  location.href = "nativecast://watch/" + code;
}

function setUpApp(code: string): void {
  // The program only exists for these.
  $("app").hidden = $("always").hidden = !/Windows NT|X11/.test(navigator.userAgent);
  $("app").onclick = () => {
    openApp(code);
    pause?.();
  };
  $("app-first").checked = load("app-first") === "1";
  $("app-first").onchange = () => save("app-first", $("app-first").checked ? "1" : "0");
}

/** Waits until somebody wants to watch here after all. */
function stay(): Promise<void> {
  say("Der Stream öffnet sich in nativecast", "Passiert nichts? Dann ist die App hier nicht installiert.");
  $("stay").hidden = false;
  return new Promise((resolve) => {
    $("stay").onclick = () => {
      $("stay").hidden = true;
      away = false;
      say("Verbinde…", "", { busy: true });
      resolve();
    };
  });
}

function showHome(): void {
  $("home").hidden = false;
  $("join").onsubmit = async (e) => {
    e.preventDefault();
    const code = codeFrom($("code").value);
    // If the check could not be loaded, the next page tells about it.
    if (!code || !(await loaded.then(() => isValidCode(code), () => true))) {
      $("join-error").textContent = "Dieser Code ist unvollständig. Kopiere ihn noch einmal ganz.";
      return;
    }
    location.href = "/t/" + code;
  };
  $("code").focus();
}

let idle: number | undefined;

/** Shows the bar and hides it again after a while. */
function wake(): void {
  $("watch").classList.remove("idle");
  clearTimeout(idle);
  idle = setTimeout(() => {
    if (playing) $("watch").classList.add("idle");
  }, 3000);
}

function setUpControls(speaker: Speaker): void {
  $("bar").hidden = false;
  setUpName();
  $("volume").value = load("volume") ?? "100";
  const apply = () => (speaker.volume.gain.value = ($("volume").valueAsNumber / 100) ** 2);
  apply();
  $("volume").oninput = () => {
    apply();
    save("volume", $("volume").value);
  };
  const refresh = () => ($("unmute").hidden = !speaker.blocked || !playing || !AudioPlayer.supported);
  speaker.context.onstatechange = refresh;
  setInterval(refresh, 500);
  $("dismiss").onclick = () => {
    dismissed = $("notice").hidden = true;
    if ($("notice-text").textContent.includes(NOTICES.blocked)) save("blocked-known", "1");
  };
  // Browsers want some click before the first sound, the button only says so.
  for (const event of ["click", "keydown"]) {
    document.addEventListener(event, () => speaker.blocked && speaker.context.resume().catch(() => {}));
  }

  const watch = $("watch");
  const toggle = () => {
    if (!document.fullscreenEnabled) return;
    (document.fullscreenElement ? document.exitFullscreen() : watch.requestFullscreen()).catch(() => {});
  };
  $("fullscreen").hidden = !document.fullscreenEnabled;
  $("fullscreen").onclick = toggle;
  $("pictures").ondblclick = toggle;
  document.onfullscreenchange = () => {
    $("fullscreen").textContent = document.fullscreenElement ? "Vollbild beenden" : "Vollbild";
  };
  for (const event of ["pointermove", "pointerdown", "keydown"]) watch.addEventListener(event, wake);
  document.addEventListener("keydown", (e) => {
    if (e.key === "f" && !e.repeat && !e.ctrlKey && !e.metaKey && !e.altKey && e.target !== $("name")) toggle();
  });
}

let awake: WakeLockSentinel | null = null;

/** Keeps the screen on. Browsers only do that by themselves for <video>. */
async function keepAwake(): Promise<void> {
  if (!playing || document.hidden || (awake && !awake.released)) return;
  awake = (await navigator.wakeLock?.request("screen").catch(() => null)) ?? null;
}

let playing = false;
let dismissed = false;

const clients: { own?: Client; public?: Client } = {};
/** What the relay next to this page wants to see. Hosts tell it to their viewers. */
let relayKey: string | undefined;
/** There is no direct way, so do not look for it once more. */
let skipDirect = false;
/** Lets us in once with a new connection, without the host being asked again. */
let pass: string | undefined;

/** Reaches the host over the relay next to this page (true), or else over a public one. */
async function connect(code: string): Promise<[Session, ownRelay: boolean]> {
  let asking: ReturnType<typeof setTimeout> | undefined;
  const wait = () => {
    asking = setTimeout(() => say("Der Streamer wird gefragt, ob du zuschauen darfst…", "", { busy: true }), ANSWER_TIME);
    return true;
  };
  try {
    return await reach(code, wait);
  } finally {
    clearTimeout(asking);
  }
}

/** `reached` is called once the host is there, but has not let us in yet. */
async function reach(code: string, reached: () => boolean): Promise<[Session, ownRelay: boolean]> {
  const usedPass = pass;
  pass = undefined;
  const own = await fetch("/ping", { cache: "no-store", signal: AbortSignal.timeout(PING_TIMEOUT) }).then(
    (r) => r.ok && (relayKey !== undefined || r.headers.get("X-Relay-Locked") !== "yes"),
    () => false,
  );
  if (own && !new URLSearchParams(location.search).has("public")) {
    clients.own ??= await Client.start(location.origin, relayKey);
    let timer: ReturnType<typeof setTimeout> | undefined;
    let late = false;
    const timeout = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        late = true;
        reject("unreachable");
      }, OWN_RELAY_TIMEOUT);
    });
    // Too late means that we are calling through a public relay already.
    const attempt = clients.own.connect(code, viewer, usedPass, () => {
      clearTimeout(timer);
      return !late && reached();
    });
    try {
      return [await Promise.race([attempt, timeout]), true];
    } catch (e) {
      attempt.catch(() => {});
      clearTimeout(timer);
      // Passes end with the stream. The code may still be good.
      if (e === "denied" && usedPass) throw "lost";
      // Hosts without the address of this page in their settings are not there.
      if (e !== "unreachable") throw e;
      skipDirect = false;
    }
  }
  clients.public ??= await Client.start();
  return [await clients.public.connect(code, viewer, undefined, reached), false];
}

/** Plays until the connection ends and returns the reason. */
async function play(code: string, speaker: Speaker): Promise<string> {
  const introduced = viewer;
  const [session, ownRelay] = await connect(code);
  $("host").textContent = session.hostName;
  $("from").hidden = !session.hostName;
  say("Verbinde direkt…", "", { busy: true });

  const clock = new Clock();
  const view = new View($("pictures"), $("choice"), clock, {
    want: (picture, wanted) => connection.want(picture, wanted),
    requestKey: (picture) => connection.requestKey(picture),
    tooMany: () => tell(NOTICES.many),
    giveUp: () => connection.end("unsupported"),
  });
  const audio = new AudioPlayer(speaker, clock);
  let bytes = 0;
  const connection: Connection = new Connection(
    session,
    ownRelay,
    (picture, packet) => {
      bytes += packet.data.length;
      clock.arrived(packet.pts, now());
      if (picture === null) audio.push(packet);
      else view.push(picture, packet);
    },
    (pictures) => view.update(pictures),
    (offer) => {
      // Only once, because it may not work.
      if (ownRelay || !offer.key || offer.key === relayKey || new URL(offer.url).origin !== location.origin) return false;
      relayKey = offer.key;
      pass = offer.pass || undefined;
      clients.own = undefined;
      return (skipDirect = true);
    },
  );
  rename = (name) => connection.send("M", name);
  pause = () => connection.end("app");
  if (viewer !== introduced) rename(viewer);
  const visible = () => {
    if (document.hidden) return;
    view.restart();
    keepAwake();
  };
  document.addEventListener("visibilitychange", visible);
  // Otherwise the host keeps sending for a while and lowers the quality for all.
  const leave = () => connection.close();
  window.addEventListener("pagehide", leave);

  let last = now();
  let hadPicture = false;
  let over = false;
  let lag = 0;
  let calm = 0;
  let patience = CALM;
  const measure = setInterval(async () => {
    const seconds = (now() - last) / 1e6;
    last = now();
    const pictures = view.measure(seconds);
    const mbps = (bytes * 8e-6) / seconds;
    bytes = 0;
    if (!connection.path) return;
    // One hiccup makes the clock wait longer, and it would take minutes to get
    // back. Where they happen again and again, the delay is needed.
    calm = clock.delayMs > lag ? 0 : calm + 1;
    lag = clock.delayMs;
    if (lag > MAX_LAG && calm >= patience) {
      patience *= 2;
      lag = calm = 0;
      clock.reset();
      view.restart();
      audio.skip();
    }
    const rtt = await connection.roundTrip().catch(() => null);
    if (over) return;
    const relay = connection.path !== "direct";
    $("path").className = connection.path;
    $("path").textContent = PATHS[connection.path] + (rtt == null ? "" : `, ${Math.round(rtt)} ms`);
    $("path").title = relay ? "Es gibt keinen direkten Weg zum Streamer. Bild und Ton sind trotzdem Ende zu Ende verschlüsselt." : "";
    const size = (p: Stats) => `${p.width}×${p.height}, ${p.fps.toFixed(0)} fps`;
    const [first, ...others] = pictures;
    const summary = first && !others.length ? size(first) : `${pictures.length} Bilder`;
    $("stats").textContent = hadPicture ? `${summary}, ${mbps.toFixed(1)} Mbit/s` : "";
    $("stats").title = others.length ? pictures.map((p) => `${p.name}: ${size(p)}`).join("\n") : "";
    window.nativecast = {
      ...first, path: connection.path, rtt, mbps, delay: clock.delayMs, pictures,
      audioPackets: audio.packets, peak: audio.peak,
      audioAhead: audio.next ? audio.next - speaker.context.currentTime : null, drift: audio.drift,
    };
    audio.peak = 0;
  }, 1000);
  const waiting = setInterval(() => {
    if (!view.started || hadPicture) return;
    hadPicture = playing = true;
    say(null);
    wake();
    keepAwake();
  }, 50);

  try {
    const opened = connection.open(!skipDirect && !new URLSearchParams(location.search).has("relay"));
    skipDirect = false;
    opened.then((path) => {
      if (over || !path) return;
      view.setSingle(path === "relay");
      const blocked = connection.blocked && !load("blocked-known");
      const silent = !AudioPlayer.supported;
      tell((silent ? NOTICES.silent : "") + (blocked ? NOTICES.blocked : "") + (path === "relay" ? NOTICES.relay : ""));
      if (!hadPicture) say("Warte auf das Bild…", "", { busy: true });
    });
    return await connection.ended;
  } finally {
    over = true;
    rename = pause = null;
    clearInterval(measure);
    clearInterval(waiting);
    document.removeEventListener("visibilitychange", visible);
    window.removeEventListener("pagehide", leave);
    playing = false;
    wake();
    awake?.release().catch(() => {});
    $("notice").hidden = true;
    connection.close();
    view.close();
    audio.close();
    $("path").textContent = $("stats").textContent = "";
  }
}

function known(reason: string): Reason {
  return reason in REASONS ? (reason as Reason) : "lost";
}

/** The last word: nothing changes until the page is loaded again. */
function fail(reason: Reason, retry = false): void {
  say(...REASONS[reason], { retry });
}

async function watch(code: string | null): Promise<void> {
  $("watch").hidden = false;
  $("retry").onclick = () => location.reload();
  if (!window.isSecureContext) return fail("insecure");
  if (!("VideoDecoder" in window)) return fail("unsupported");
  say("Lädt…", "", { busy: true });
  try {
    await loaded;
  } catch (e) {
    console.error(e);
    return fail("unloaded", true);
  }
  if (!code || !isValidCode(code)) return fail("invalid");
  say("Verbinde…", "", { busy: true });
  // Everything else works with the whole code, older apps included.
  for (;;) {
    try {
      code = await findCode(code);
      break;
    } catch (e) {
      const reason = typeof e === "string" ? known(e) : "network";
      say(...REASONS[reason], { busy: true });
      await new Promise((resolve) => setTimeout(resolve, RETRY));
    }
  }
  if (load("app-first") === "1") openApp(code);
  const speaker = new Speaker();
  setUpControls(speaker);
  setUpApp(code);
  say("Verbinde…", "", { busy: true });
  for (;;) {
    if (away) await stay();
    let reason: Reason;
    try {
      const end = await play(code, speaker);
      if (end === "change") continue;
      reason = known(end);
    } catch (e) {
      if (typeof e !== "string") console.error(e);
      reason = typeof e === "string" ? known(e) : "network";
    }
    if (away) continue;
    if (FINAL.includes(reason)) return fail(reason, true);
    say(...REASONS[reason], { busy: true });
    await new Promise((resolve) => setTimeout(resolve, RETRY));
  }
}

const loaded = init({ module_or_path: "/nativecast_web_bg.wasm" });
loaded.catch(() => {});
// Only this part changes when somebody opens another link of this kind.
window.addEventListener("hashchange", () => location.reload());
if (/^\/(t\/?)?$/.test(location.pathname) && location.hash.length < 2) showHome();
else await watch(codeFrom(location.pathname + location.hash));
