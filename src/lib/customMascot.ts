// The user's own mascot: one picture, or one for each state. The files are
// kept by the backend (src-tauri/src/mascot.rs) beside the app's state; here
// they are data URLs, shared by the main window and the macOS panel.

import { computed, ref } from "vue";

import { api, events } from "./api";
import type { MascotState } from "./mascot";

export type MascotImages = Partial<Record<MascotState, string>>;

export const MASCOT_STATES: MascotState[] = ["offline", "connecting", "connected"];
export const MASCOT_TYPES = "image/png,image/jpeg,image/webp,image/gif";

/** The backend refuses more than this (MAX_BYTES in mascot.rs). */
const MAX_BYTES = 3 * 1024 * 1024;
/** Enough for the largest place it is shown in, a TV. */
const SIDE = 512;

export const mascotImages = ref<MascotImages>({});
export const hasCustomMascot = computed(() => MASCOT_STATES.some((state) => mascotImages.value[state]));

/** The picture for a state; without its own it is one of the others. */
export function pictureFor(images: MascotImages, state: MascotState): string | undefined {
  return images[state] ?? images.connected ?? images.offline ?? images.connecting;
}

async function load() {
  mascotImages.value = (await api.customMascot().catch(() => null)) ?? {};
}

export async function followCustomMascot() {
  await events.customMascot(() => void load());
  await load();
}

function dataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

/** A file as the picture to keep: made smaller, which also drops the photo's
 * metadata (place, camera). A GIF is kept as it is, for its animation.
 * Throws "type" or "size", the keys of the messages in the settings. */
export async function preparePicture(file: File): Promise<string> {
  if (!MASCOT_TYPES.split(",").includes(file.type)) throw new Error("type");
  if (file.type === "image/gif") {
    if (file.size > MAX_BYTES) throw new Error("size");
    return dataUrl(file);
  }
  const url = URL.createObjectURL(file);
  try {
    const image = new Image();
    image.src = url;
    await image.decode().catch(() => {
      throw new Error("type");
    });
    const scale = Math.min(1, SIDE / Math.max(image.naturalWidth, image.naturalHeight));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(image.naturalWidth * scale));
    canvas.height = Math.max(1, Math.round(image.naturalHeight * scale));
    canvas.getContext("2d")!.drawImage(image, 0, 0, canvas.width, canvas.height);
    // WebKit has no WebP encoder and gives a PNG instead: both are fine.
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/webp", 0.9));
    if (!blob) throw new Error("type");
    if (blob.size > MAX_BYTES) throw new Error("size");
    return await dataUrl(blob);
  } finally {
    URL.revokeObjectURL(url);
  }
}
