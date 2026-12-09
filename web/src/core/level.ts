// The fader law both apps share (desktop-NOTES: X32-like, four straight-dB segments by travel):
// off at the bottom, -60 dB at 6.25%, -30 at 25%, -10 at 50%, 0 dB at 75%, +10 at the top.

const LAW: [number, number][] = [[0.0625, -60], [0.25, -30], [0.5, -10], [0.75, 0], [1, 10]];

/** dB (null is off) to 0..1 of full travel */
export const dbToPos = (db: number | null): number => {
  if (db === null || db <= -60) return db === null ? 0 : 0.0625;
  if (db >= 10) return 1;
  for (let i = 1; i < LAW.length; i++) {
    const [p1, d1] = LAW[i]!; const [p0, d0] = LAW[i - 1]!;
    if (db <= d1) return p0 + ((db - d0) / (d1 - d0)) * (p1 - p0);
  }
  return 1;
};

/** 0..1 of full travel to dB in 0.1 steps; the lowest 3% is off (null) */
export const posToDb = (pos: number): number | null => {
  if (pos < 0.03) return null;
  if (pos <= 0.0625) return -60;
  for (let i = 1; i < LAW.length; i++) {
    const [p1, d1] = LAW[i]!; const [p0, d0] = LAW[i - 1]!;
    if (pos <= p1) return Math.round((d0 + ((pos - p0) / (p1 - p0)) * (d1 - d0)) * 10) / 10;
  }
  return 10;
};
