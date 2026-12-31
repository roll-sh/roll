/** A knock on glass, made in the browser. Silent until somebody asks to hear it (`listen`). */
let audio: AudioContext | null = null;

export function listen(on: boolean) {
  if (!on) return void audio?.suspend();
  audio ??= new AudioContext();
  void audio.resume().then(() => {
    knock(0.5);
    setTimeout(() => knock(0.5), 230);
  });
}

export function knock(volume: number) {
  if (audio?.state !== "running") return;
  const t = audio.currentTime;
  const osc = audio.createOscillator();
  const gain = audio.createGain();
  osc.type = "triangle";
  osc.frequency.setValueAtTime(420, t);
  osc.frequency.exponentialRampToValueAtTime(130, t + 0.06);
  gain.gain.setValueAtTime(volume, t);
  gain.gain.exponentialRampToValueAtTime(0.001, t + 0.13);
  osc.connect(gain).connect(audio.destination);
  osc.start(t);
  osc.stop(t + 0.15);
}
