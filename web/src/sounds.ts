// Plays the sounds of a stream and lets the viewer choose between them.

import type { Clock } from "../client/pkg/nativecast_web.js";
import type { Packet, Sound } from "./connection.ts";
import { AudioPlayer, type Speaker } from "./player.ts";

/** What the viewer has chosen for a sound. */
interface Choice {
  on: boolean;
  /** From 0 to 100. */
  volume: number;
}

export class Sounds {
  private sounds: Sound[] = [];
  private readonly choices = new Map<number, Choice>();
  private readonly players = new Map<number, AudioPlayer>();
  private packets = 0;

  /** `area` gets the controls. `want` tells the host the numbers of what is heard. */
  constructor(
    private readonly speaker: Speaker,
    private readonly clock: Clock,
    private readonly area: HTMLElement,
    private readonly want: (numbers: number[]) => void,
  ) {}

  /** Follows the list of the host. It is empty if there is only one sound. */
  update(sounds: Sound[]): void {
    this.sounds = sounds;
    this.changed();
  }

  push(packet: Packet): void {
    this.packets++;
    // Older hosts number the only one as well.
    const number = this.sounds.length ? packet.mark : 0;
    let player = this.players.get(number);
    if (!player) {
      player = new AudioPlayer(this.speaker, this.clock);
      this.players.set(number, player);
      this.applyVolumes();
    }
    player.push(packet);
  }

  /** Forgets the sound that is waiting, after the clock was set forward. */
  skip(): void {
    this.players.forEach((p) => p.skip());
  }

  /** Numbers for whoever looks into problems, since the last call. */
  measure(): Record<string, unknown> {
    const players = [...this.players.values()];
    const latest = players.reduce<AudioPlayer | null>((a, b) => (a && a.next >= b.next ? a : b), null);
    const result = {
      sounds: this.sounds.map((s) => ({ ...s, heard: this.hears(s), peak: this.players.get(s.number)?.peak ?? 0 })),
      audioPackets: this.packets,
      peak: Math.max(0, ...players.map((p) => p.peak)),
      audioAhead: latest?.next ? latest.next - this.speaker.context.currentTime : null,
      drift: latest?.drift ?? 0,
    };
    players.forEach((p) => (p.peak = 0));
    return result;
  }

  close(): void {
    this.players.forEach((p) => p.close());
    this.players.clear();
    this.area.replaceChildren();
    this.area.hidden = true;
  }

  private choice(sound: Sound): Choice {
    let choice = this.choices.get(sound.number);
    if (!choice) this.choices.set(sound.number, (choice = { on: true, volume: 100 }));
    return choice;
  }

  /** The first one with everything that is on, or else whatever is on. */
  private hears(sound: Sound): boolean {
    const whole = this.sounds.find((s) => s.whole && this.choice(s).on);
    return whole ? whole === sound : this.choice(sound).on;
  }

  private toggle(sound: Sound): void {
    const on = !this.hears(sound);
    // It is already part of that one and takes its place.
    if (on) this.sounds.filter((s) => s.whole).forEach((s) => (this.choice(s).on = false));
    this.choice(sound).on = on;
    this.changed();
  }

  private changed(): void {
    const heard = this.sounds.filter((s) => this.hears(s));
    // 0 is none of them, and nothing at all stands for a single one with everything.
    this.want(heard.length || !this.sounds.length ? heard.map((s) => s.number) : [0]);
    for (const [number, player] of this.players) {
      if (heard.some((s) => s.number === number)) continue;
      player.close();
      this.players.delete(number);
    }
    this.applyVolumes();
    this.show(heard);
  }

  private applyVolumes(): void {
    for (const [number, player] of this.players) {
      const sound = this.sounds.find((s) => s.number === number);
      // The host may not know for a moment that it is not wanted any more.
      player.volume.gain.value = !sound ? 1 : this.hears(sound) ? (this.choice(sound).volume / 100) ** 2 : 0;
    }
  }

  private show(heard: Sound[]): void {
    const whole = heard.some((s) => s.whole);
    this.area.hidden = !this.sounds.length;
    this.area.replaceChildren(...this.sounds.map((sound) => {
      const on = heard.includes(sound);
      const element = document.createElement("span");
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = `${on ? "🔊" : "🔇"} ${sound.name}`;
      button.title = whole && !on ? `${sound.name}: ist im Ton des Monitors schon enthalten` : sound.name;
      button.setAttribute("aria-pressed", String(on));
      button.onclick = () => this.toggle(sound);
      element.append(button);
      if (on && heard.length > 1) {
        const choice = this.choice(sound);
        const slider = document.createElement("input");
        Object.assign(slider, { type: "range", min: "0", max: "100", value: String(choice.volume) });
        slider.setAttribute("aria-label", `Lautstärke von ${sound.name}`);
        slider.oninput = () => {
          choice.volume = slider.valueAsNumber;
          this.applyVolumes();
        };
        element.append(slider);
      }
      return element;
    }));
  }
}
