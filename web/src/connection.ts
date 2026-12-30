// Gets media packets from the host: directly through WebRTC if there is a way,
// otherwise through the relay that also carried the handshake.

import type { Session } from "../client/pkg/nativecast_web.js";
import { ICE_SERVERS } from "./config.ts";

const DIRECT_TIMEOUT = 8000;
// With a fast relay of our own, waiting is not worth it.
const DIRECT_TIMEOUT_OWN_RELAY = 4000;
/** If the host is ready just then, it has to hear about the relay before its end closes. */
const CLOSE_DELAY = 5000;
const OFFER_TIMEOUT = 1000;
const MEDIA_HEADER = 13;

/** An encoded picture or piece of sound. `pts` is in µs. */
export interface Packet {
  pts: number;
  /** Not 0 for keyframes. For sound it is the number of the sound. */
  mark: number;
  data: Uint8Array<ArrayBuffer>;
}

/** One of the pictures that are shared at the same time. */
export interface Picture {
  /** 0 if the host only knows one, which has no name then. */
  number: number;
  name: string;
}

/** One of the sounds that the host transmits separately. */
export interface Sound {
  number: number;
  /** Contains all the others, so either this one is needed or those. */
  whole: boolean;
  name: string;
}

/** Address and key of the host's own relay, and what to call with there instead of the code. */
export interface Offer {
  url: string;
  key: string;
  pass: string;
}

export type Path = "direct" | "own-relay" | "relay";

/**
 * Messages to the host: offer, address, use the relay (with a report for its
 * log), send a keyframe, largest useful size of a picture, round-trip time, new
 * name of the viewer, sounds to transmit.
 */
type Kind = "S" | "O" | "C" | "R" | "K" | "L" | "T" | "M";

export class Connection {
  path: Path | null = null;
  /** Whether this browser allows no direct connections at all. */
  blocked = false;
  /** Resolves with a keyword that tells why the connection ended. */
  readonly ended: Promise<string>;
  end!: (reason: string) => void;
  /** Nothing if the host has none. */
  private offer: Promise<Offer | null>;
  private onOffer!: (offer: Offer | null) => void;
  private over = false;
  private pc: RTCPeerConnection | null = null;
  private own: string[] = [];
  private theirs: string[] = [];
  private sending: Promise<void> = Promise.resolve();
  private onAnswer: (kind: string, body: string) => void = () => {};

  /** `onPacket` gets the number of a picture, or null for sound. */
  constructor(
    private readonly session: Session,
    private readonly ownRelay: boolean,
    private readonly onPacket: (picture: number | null, packet: Packet) => void,
    private readonly onPictures: (pictures: Picture[]) => void,
    /** Gets an empty list if there is only one. */
    private readonly onSounds: (sounds: Sound[]) => void,
    /** Whether to rather call again through this relay than to use a public one. */
    private readonly canChange: (offer: Offer) => boolean,
  ) {
    this.ended = new Promise((resolve) => (this.end = resolve));
    this.offer = new Promise((resolve) => (this.onOffer = resolve));
    this.ended.then(() => (this.over = true));
    session.closed().then(this.end);
  }

  send(kind: Kind, body: string | number[] = ""): void {
    const bytes = typeof body === "string" ? new TextEncoder().encode(body) : Uint8Array.from(body);
    this.sending = this.sending.then(() => this.session.send(kind, bytes)).catch(() => {});
  }

  /** The host only sends what is wanted. Older ones always send their only picture. */
  want(picture: number, wanted: boolean): void {
    // Width and height, either without a limit or nothing at all.
    if (this.session.numbered) this.send("L", [picture, ...Array<number>(4).fill(wanted ? 255 : 0)]);
  }

  requestKey(picture: number): void {
    this.send("K", this.session.numbered ? [picture] : "");
  }

  /**
   * Finds a way for the media. Returns `null` if the connection ended before that.
   * The host tells its pictures as soon as it uses that way.
   */
  async open(allowDirect = true): Promise<Path | null> {
    this.session.listen((kind: string, body: string) => {
      if (kind === "P") this.onPictures(parsePictures(body));
      else if (kind === "S") this.onSounds(parseSounds(body));
      else if (kind === "Y") {
        const [url = "", key = "", pass = ""] = body.split("\n");
        this.onOffer({ url, key, pass });
      }
      else this.onAnswer(kind, body);
    });
    if (!this.session.numbered) this.onPictures([{ number: 0, name: "" }]);
    const ended = this.ended.then(() => false);
    const direct = allowDirect && (await Promise.race([this.openDirect(), ended]).catch((e) => console.warn("WebRTC:", e?.message ?? e)));
    if (this.over) return null;
    // Comes right after the start, but it may be over before that.
    if (!direct) setTimeout(() => this.onOffer(null), OFFER_TIMEOUT);
    const offer = direct ? null : await Promise.race([this.offer, this.ended.then(() => null)]);
    if (this.over) return null;
    if (offer && this.canChange(offer)) {
      this.pc?.close();
      this.end("change");
      return null;
    }
    if (!direct) {
      setTimeout(() => this.pc?.close(), CLOSE_DELAY);
      this.session.receive((picture: number | null, pts: number, mark: number, data: Uint8Array<ArrayBuffer>) => this.onPacket(picture, { pts, mark, data }));
      this.send("R", this.report());
    }
    this.path = direct ? "direct" : this.ownRelay ? "own-relay" : "relay";
    return this.path;
  }

  /** What was tried, for the log of the host. */
  private report(): string {
    const kinds = (list: string[]) => (list.length ? [...new Set(list)].join(" ") : "keine");
    return `Adressen Browser: ${this.blocked ? "WebRTC gesperrt" : kinds(this.own)}, Host: ${kinds(this.theirs)}`;
  }

  private async openDirect(): Promise<true> {
    if (!("RTCPeerConnection" in window)) {
      this.blocked = true;
      throw new Error("vom Browser abgeschaltet");
    }
    const pc = (this.pc = new RTCPeerConnection({ iceServers: ICE_SERVERS }));
    let blocked!: (reason: Error) => void;
    const failed = new Promise<never>((_, reject) => {
      blocked = reject;
      setTimeout(() => reject(new Error("keine direkte Verbindung")), this.ownRelay ? DIRECT_TIMEOUT_OWN_RELAY : DIRECT_TIMEOUT);
      pc.addEventListener("connectionstatechange", () => {
        if (pc.connectionState === "failed") {
          reject(new Error("keine direkte Verbindung"));
          // After the start only a new connection helps.
          if (this.path === "direct") this.end("lost");
        }
      });
      this.onAnswer = (kind, body) => {
        if (kind === "A") this.theirs = body.split("\n").filter((l) => l.startsWith("a=candidate")).map(kindOf);
        if (kind === "A") pc.setRemoteDescription({ type: "answer", sdp: body }).catch(reject);
        if (kind === "N") reject(new Error("Host kann keine direkte Verbindung aufbauen"));
      };
    });
    failed.catch(() => {});
    const opened = ["video", "audio"].map((name) => {
      const channel = pc.createDataChannel(name);
      channel.binaryType = "arraybuffer";
      // Pieces of different pictures may alternate.
      const numbered = name === "video" && this.session.numbered;
      const assemblers = new Map<number, Assembler>();
      channel.onmessage = (e: MessageEvent<ArrayBuffer>) => {
        const message = new Uint8Array(e.data);
        const picture = numbered ? message[1]! : 0;
        let assembler = assemblers.get(picture);
        if (!assembler) {
          assembler = new Assembler((packet) => this.onPacket(name === "video" ? picture : null, packet));
          assemblers.set(picture, assembler);
        }
        assembler.push(message[0] === 1, message.subarray(numbered ? 2 : 1));
      };
      return new Promise<unknown>((resolve) => (channel.onopen = resolve));
    });
    pc.onicegatheringstatechange = () => {
      // Some browsers and VPNs switch WebRTC off this way.
      if (pc.iceGatheringState === "complete" && !this.own.length) {
        this.blocked = true;
        blocked(new Error("vom Browser gesperrt"));
      }
    };
    // The offer has to arrive before the addresses.
    const waiting: string[] = [];
    let offered = false;
    pc.onicecandidate = ({ candidate }) => {
      if (!candidate?.candidate) return;
      this.own.push(kindOf(candidate.candidate));
      if (offered) this.send("C", candidate.candidate);
      else waiting.push(candidate.candidate);
    };
    await pc.setLocalDescription();
    this.send("O", pc.localDescription!.sdp);
    offered = true;
    waiting.forEach((c) => this.send("C", c));
    await Promise.race([Promise.all(opened), failed]);
    return true;
  }

  /** Round-trip time in ms on the path in use. */
  async roundTrip(): Promise<number | null> {
    if (this.path !== "direct" || !this.pc) return this.session.rtt;
    for (const s of (await this.pc.getStats()).values()) {
      if (s.type === "candidate-pair" && s.nominated && s.state === "succeeded" && s.currentRoundTripTime != null) {
        const ms = Math.round(s.currentRoundTripTime * 1000);
        this.send("T", String(ms));
        return ms;
      }
    }
    return null;
  }

  close(): void {
    this.end("lost");
    this.pc?.close();
    this.session.close();
  }
}

/** One line for each picture, with its number and its name. */
function parsePictures(text: string): Picture[] {
  return text.split("\n").filter(Boolean).map((line) => {
    const space = line.indexOf(" ");
    return { number: Number(line.slice(0, space)), name: line.slice(space + 1) };
  });
}

/** One line for each sound: its number, `*` if it contains the others, and its name. */
function parseSounds(text: string): Sound[] {
  return text.split("\n").filter(Boolean).map((line) => {
    const [number, whole, ...name] = line.split(" ");
    return { number: Number(number), whole: whole === "*", name: name.join(" ") };
  });
}

/** For example "srflx/v4" for a public address. */
function kindOf(candidate: string): string {
  const parts = candidate.trim().split(" ");
  const address = parts[4] ?? "";
  return `${parts[7]}/${address.endsWith(".local") ? "verdeckt" : address.includes(":") ? "v6" : "v4"}`;
}

/** Puts packets together again that were cut into messages. */
class Assembler {
  private packet: Packet | null = null;
  private filled = 0;

  constructor(private readonly emit: (packet: Packet) => void) {}

  /** `starts` tells whether a new packet begins with this. */
  push(starts: boolean, content: Uint8Array): void {
    if (starts) {
      // An unfinished packet before this one was given up by the host.
      const head = new DataView(content.buffer, content.byteOffset, MEDIA_HEADER);
      this.packet = {
        pts: Number(head.getBigUint64(4, true)),
        mark: head.getUint8(12),
        data: new Uint8Array(head.getUint32(0, true)),
      };
      this.filled = 0;
      content = content.subarray(MEDIA_HEADER);
    }
    if (!this.packet) return;
    this.packet.data.set(content, this.filled);
    this.filled += content.length;
    if (this.filled === this.packet.data.length) {
      const done = this.packet;
      this.packet = null;
      this.emit(done);
    }
  }
}
