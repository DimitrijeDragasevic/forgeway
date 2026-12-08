function createAudioContext(): AudioContext | null {
  if (typeof window === 'undefined') {
    return null;
  }
  const AudioCtx =
    window.AudioContext ??
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (!AudioCtx) {
    return null;
  }
  try {
    return new AudioCtx();
  } catch {
    return null;
  }
}

/**
 * Crystalline two-voice harmonic alert chime (Protoss-inspired resonant descent).
 */
export function playAlarmChime(): void {
  const ctx = createAudioContext();
  if (!ctx) {
    return;
  }
  try {
    const now = ctx.currentTime;
    const osc = ctx.createOscillator();
    const harmonic = ctx.createOscillator();
    const gain = ctx.createGain();
    const harmonicGain = ctx.createGain();

    osc.type = 'triangle';
    osc.frequency.setValueAtTime(880, now);
    osc.frequency.setValueAtTime(659.25, now + 0.12);

    harmonic.type = 'sine';
    harmonic.frequency.setValueAtTime(1318.5, now);
    harmonic.frequency.setValueAtTime(987.77, now + 0.12);

    gain.gain.setValueAtTime(0.075, now);
    gain.gain.exponentialRampToValueAtTime(0.001, now + 0.32);

    harmonicGain.gain.setValueAtTime(0.032, now);
    harmonicGain.gain.exponentialRampToValueAtTime(0.001, now + 0.28);

    osc.connect(gain);
    harmonic.connect(harmonicGain);
    gain.connect(ctx.destination);
    harmonicGain.connect(ctx.destination);

    osc.start(now);
    harmonic.start(now);
    osc.stop(now + 0.34);
    harmonic.stop(now + 0.3);
    osc.onended = () => {
      void ctx.close().catch(() => {});
    };
  } catch {
    // Ignore autoplay or headless audio restrictions.
  }
}

/**
 * Soft ascending psionic crystal triad played when an Ed25519 DSSE proof verifies.
 */
export function playCrystalVerifyChime(): void {
  const ctx = createAudioContext();
  if (!ctx) {
    return;
  }
  try {
    const now = ctx.currentTime;
    const notes = [880, 1108.73, 1318.51];
    notes.forEach((freq, idx) => {
      const start = now + idx * 0.065;
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = 'sine';
      osc.frequency.setValueAtTime(freq, start);
      gain.gain.setValueAtTime(0.045, start);
      gain.gain.exponentialRampToValueAtTime(0.001, start + 0.22);
      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start(start);
      osc.stop(start + 0.24);
      if (idx === notes.length - 1) {
        osc.onended = () => {
          void ctx.close().catch(() => {});
        };
      }
    });
  } catch {
    // Ignore autoplay or headless audio restrictions.
  }
}
