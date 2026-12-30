// Decodes and presents video and sound. Times are in µs like the host's
// timestamps; `clock` maps those to our own time.

import type { Clock } from "../client/pkg/nativecast_web.js";
import type { Packet } from "./connection.ts";

const DECODE_LEAD = 40_000;
const MAX_QUEUED = 30;
/** Every keyframe costs all viewers quality, so ask for one at most this often. */
const KEY_INTERVAL = 1_000_000;
/** The decoder is given up after failing this often without a single picture. */
const MAX_FAILURES = 3;

export const now = () => performance.now() * 1000;

export class VideoPlayer {
  /** Pictures since this was last set to 0. */
  shown = 0;
  codec: string | null = null;
  error: string | null = null;
  private readonly context: CanvasRenderingContext2D;
  private readonly timer: number;
  private readonly packets: Packet[] = [];
  private readonly frames: VideoFrame[] = [];
  private decoder: VideoDecoder | null = null;
  private needKey = true;
  private asked = -KEY_INTERVAL;
  private failures = 0;
  private closed = false;

  constructor(
    private readonly canvas: HTMLCanvasElement,
    private readonly clock: Clock,
    private readonly requestKey: () => void,
    private readonly giveUp: () => void,
    private readonly resized: () => void,
  ) {
    this.context = canvas.getContext("2d", { alpha: false, desynchronized: true })!;
    this.timer = setInterval(() => this.decodeDue(), 8);
    const draw = () => {
      if (this.closed) return;
      this.decodeDue();
      this.present();
      requestAnimationFrame(draw);
    };
    requestAnimationFrame(draw);
  }

  push(packet: Packet): void {
    // Nobody sees the picture in a hidden tab, and nothing would present it.
    if (document.hidden) return this.restart(false);
    this.packets.push(packet);
  }

  /** Continues with the next keyframe. */
  restart(ask = true): void {
    this.packets.length = 0;
    this.needKey = true;
    if (ask) this.askKey();
  }

  /** Frees the decoder while nobody can see the picture. The last one stays. */
  pause(): void {
    this.restart(false);
    this.shown = this.failures = 0;
    if (this.decoder && this.decoder.state !== "closed") this.decoder.close();
    this.decoder = null;
    this.frames.splice(0).forEach((f) => f.close());
  }

  private decodeDue(): void {
    for (let packet; (packet = this.packets[0]); ) {
      const due = this.clock.due(packet.pts);
      if (due === undefined || due > now() + DECODE_LEAD) return;
      this.packets.shift();
      this.decode(packet);
    }
  }

  private decode(packet: Packet): void {
    if (this.needKey) {
      if (!packet.mark) return this.askKey();
      const codec = codecOf(packet.data);
      if (!codec) return;
      this.configure(codec);
      this.needKey = false;
    } else if (packet.mark) {
      // The host may change the resolution or encoder in between.
      const codec = codecOf(packet.data);
      if (codec && codec !== this.codec) this.configure(codec);
    }
    if (!this.decoder) return this.restart();
    if (this.decoder.decodeQueueSize > MAX_QUEUED) return this.restart();
    try {
      const type = packet.mark ? "key" : "delta";
      this.decoder.decode(new EncodedVideoChunk({ type, timestamp: packet.pts, data: packet.data }));
    } catch (e) {
      this.fail(e as Error);
    }
  }

  /** If this is too early, the next packet that cannot be used asks again. */
  private askKey(): void {
    if (now() - this.asked < KEY_INTERVAL) return;
    this.asked = now();
    this.requestKey();
  }

  private configure(codec: string): void {
    this.codec = codec;
    let decoder = this.decoder;
    if (decoder?.state === "configured") {
      decoder.reset();
    } else {
      const created = new VideoDecoder({
        output: (frame) => void this.frames.push(frame),
        error: (e) => {
          if (created === this.decoder) this.fail(e);
        },
      });
      this.decoder = decoder = created;
    }
    decoder.configure({ codec, optimizeForLatency: true });
  }

  private fail(e: Error): void {
    console.warn("Video:", e.message);
    this.error = e.message;
    if (this.decoder && this.decoder.state !== "closed") this.decoder.close();
    this.decoder = null;
    if (++this.failures >= MAX_FAILURES) return this.giveUp();
    this.restart();
  }

  private present(): void {
    let current: VideoFrame | null = null;
    for (let next; (next = this.frames[0]) && (this.clock.due(next.timestamp) ?? 0) <= now(); ) {
      current?.close();
      current = next;
      this.frames.shift();
    }
    // Decoders stop when too many of their pictures are kept.
    while (this.frames.length > 8) this.frames.shift()?.close();
    if (!current) return;
    const { displayWidth: width, displayHeight: height } = current;
    if (this.canvas.width !== width || this.canvas.height !== height) {
      this.canvas.width = width;
      this.canvas.height = height;
      this.resized();
    }
    this.context.drawImage(current, 0, 0);
    current.close();
    this.shown++;
    this.failures = 0;
    this.error = null;
  }

  close(): void {
    this.closed = true;
    clearInterval(this.timer);
    this.pause();
  }
}

/** Codec string from the parameter set (NAL type 7) in front of a keyframe. */
function codecOf(data: Uint8Array): string | null {
  for (let i = 0; i + 6 < Math.min(data.length, 256); i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1 && (data[i + 3]! & 31) === 7) {
      return "avc1." + Array.from(data.subarray(i + 4, i + 7), (n) => n.toString(16).padStart(2, "0")).join("");
    }
  }
  return null;
}

/** One for the whole page, because browsers want a click before the first sound. */
export class Speaker {
  readonly context = new AudioContext({ latencyHint: "interactive", sampleRate: 48_000 });
  readonly volume = this.context.createGain();

  constructor() {
    this.volume.connect(this.context.destination);
  }

  get blocked(): boolean {
    return this.context.state !== "running";
  }
}

export class AudioPlayer {
  static readonly supported = "AudioDecoder" in window;
  /** When the next piece of sound starts, or 0. */
  next = 0;
  /** How far sound and picture are apart, in seconds. */
  drift = 0;
  peak = 0;
  /** Together with that of the speaker. */
  readonly volume: GainNode;
  private decoder: AudioDecoder | null = null;
  private closed = !AudioPlayer.supported;
  private readonly scheduled = new Set<AudioBufferSourceNode>();

  constructor(
    private readonly speaker: Speaker,
    private readonly clock: Clock,
  ) {
    this.volume = speaker.context.createGain();
    this.volume.connect(speaker.volume);
    if (!this.closed) this.decoder = this.configure();
  }

  private configure(): AudioDecoder {
    const decoder = new AudioDecoder({
      output: (data) => this.play(data),
      error: (e) => {
        console.warn("Ton:", e.message);
        this.decoder = null;
      },
    });
    decoder.configure({ codec: "opus", sampleRate: 48_000, numberOfChannels: 2 });
    return decoder;
  }

  push(packet: Packet): void {
    if (this.closed) return;
    this.decoder ??= this.configure();
    this.decoder.decode(new EncodedAudioChunk({ type: "key", timestamp: packet.pts, data: packet.data }));
  }

  private play(data: AudioData): void {
    const { context } = this.speaker;
    const { numberOfFrames: frames, numberOfChannels: channels, sampleRate, timestamp } = data;
    const buffer = context.createBuffer(channels, frames, sampleRate);
    for (let c = 0; c < channels; c++) {
      data.copyTo(buffer.getChannelData(c), { planeIndex: c, format: "f32-planar" });
    }
    data.close();
    for (const s of buffer.getChannelData(0)) this.peak = Math.max(this.peak, Math.abs(s));
    const due = this.clock.due(timestamp);
    if (this.speaker.blocked || due === undefined) return void (this.next = 0);

    const latency = context.outputLatency || context.baseLatency || 0;
    const wanted = context.currentTime + (due - now()) / 1e6 - latency;
    // The clocks of page and sound card differ, so single readings are noisy.
    this.drift = this.next ? this.drift * 0.95 + (wanted - this.next) * 0.05 : 0;
    if (!this.next || Math.abs(wanted - this.next) > 0.25 || Math.abs(this.drift) > 0.06 || this.next < context.currentTime) {
      this.next = Math.max(wanted, context.currentTime);
      this.drift = 0;
    }
    const source = context.createBufferSource();
    source.buffer = buffer;
    // Inaudible, but keeps sound and picture together.
    const rate = 1 - Math.max(-0.004, Math.min(0.004, Math.abs(this.drift) < 0.004 ? 0 : this.drift * 0.2));
    source.playbackRate.value = rate;
    source.connect(this.volume);
    source.start(this.next);
    this.scheduled.add(source);
    source.onended = () => this.scheduled.delete(source);
    this.next += buffer.duration / rate;
  }

  /** Forgets the sound that is waiting, after the clock was set forward. */
  skip(): void {
    this.scheduled.forEach((source) => source.stop());
    this.next = 0;
  }

  close(): void {
    this.skip();
    if (this.decoder && this.decoder.state !== "closed") this.decoder.close();
    this.decoder = null;
    this.closed = true;
    this.volume.disconnect();
  }
}
