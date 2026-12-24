// A small still picture of a session, kept only as an in-memory canvas: it is never encoded,
// stored or sent, and it is gone as soon as nothing references the canvas.

export const SNAPSHOT_WIDTH = 640;
export const SNAPSHOT_HEIGHT = 360;

// Pure: the source fitted into the snapshot box (never enlarged), or null without a usable size.
export function snapshotSize(width, height) {
  if (!(width > 0 && height > 0)) return null;
  const scale = Math.min(1, SNAPSHOT_WIDTH / width, SNAPSHOT_HEIGHT / height);
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)) };
}

/** @returns {?HTMLCanvasElement} */
export function drawSnapshot(source, width, height) {
  const size = snapshotSize(width, height);
  if (!size) return null;
  const canvas = document.createElement('canvas');
  canvas.width = size.width;
  canvas.height = size.height;
  const context = canvas.getContext('2d');
  if (!context) return null;
  context.imageSmoothingQuality = 'high';
  context.drawImage(source, 0, 0, size.width, size.height);
  return canvas;
}
