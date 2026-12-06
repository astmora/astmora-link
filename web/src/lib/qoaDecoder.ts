/**
 * Pure TypeScript QOA (Quite OK Audio) frame decoder.
 *
 * Bit-for-bit compatible with Dominic Szablewski's QOA spec and `crates/node-core/src/qoa.rs`.
 * Uses 32-bit `(hi, lo)` shifts (no BigInt overhead in the hot loop) and reusable LMS scratch arrays.
 */

export const QOA_LMS_LEN = 4;
export const QOA_SLICE_LEN = 20;
export const QOA_SLICES_PER_FRAME = 256;
export const QOA_FRAME_LEN = QOA_SLICES_PER_FRAME * QOA_SLICE_LEN;
export const QOA_MAX_CHANNELS = 8;

/**
 * Flattened `[16][8]` dequantization table (`index = (scalefactor << 3) | quantized`).
 */
const QOA_DEQUANT_TAB = new Int16Array([
  1, -1, 3, -3, 5, -5, 7, -7,
  5, -5, 18, -18, 32, -32, 49, -49,
  16, -16, 53, -53, 95, -95, 147, -147,
  34, -34, 113, -113, 203, -203, 315, -315,
  63, -63, 210, -210, 378, -378, 588, -588,
  104, -104, 345, -345, 621, -621, 966, -966,
  158, -158, 528, -528, 950, -950, 1477, -1477,
  228, -228, 760, -760, 1368, -1368, 2128, -2128,
  316, -316, 1053, -1053, 1895, -1895, 2947, -2947,
  422, -422, 1405, -1405, 2529, -2529, 3934, -3934,
  548, -548, 1828, -1828, 3290, -3290, 5117, -5117,
  696, -696, 2320, -2320, 4176, -4176, 6496, -6496,
  868, -868, 2893, -2893, 5207, -5207, 8099, -8099,
  1064, -1064, 3548, -3548, 6386, -6386, 9933, -9933,
  1286, -1286, 4288, -4288, 7718, -7718, 12005, -12005,
  1536, -1536, 5120, -5120, 9216, -9216, 14336, -14336,
]);

// Reusable synchronous scratch buffers for per-channel LMS states (zero GC per frame).
const lmsHistory = new Int32Array(QOA_MAX_CHANNELS * QOA_LMS_LEN);
const lmsWeights = new Int32Array(QOA_MAX_CHANNELS * QOA_LMS_LEN);

export interface DecodedQoaFrame {
  rate: number;
  channels: number;
  samples: number;
  pcm: Int16Array;
}

/**
 * Decodes a single self-contained QOA frame payload into interleaved `Int16Array` PCM.
 * Returns `null` if the frame header or payload is malformed or truncated.
 */
export function decodeQoaFrame(bytes: Uint8Array): DecodedQoaFrame | null {
  if (bytes.byteLength < 8) {
    return null;
  }

  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const channels = bytes[0];
  if (channels === 0 || channels > QOA_MAX_CHANNELS) {
    return null;
  }

  const rate = (bytes[1] << 16) | (bytes[2] << 8) | bytes[3];
  if (rate === 0) {
    return null;
  }

  const samples = view.getUint16(4, false);
  if (samples === 0 || samples > QOA_FRAME_LEN) {
    return null;
  }

  const fsize = view.getUint16(6, false);
  const slices = Math.ceil(samples / QOA_SLICE_LEN);
  const expectedSize = 8 + channels * 16 + slices * channels * 8;
  if (fsize !== expectedSize || bytes.byteLength < expectedSize) {
    return null;
  }

  let offset = 8;
  for (let c = 0; c < channels; c++) {
    const base = c << 2;
    lmsHistory[base] = view.getInt16(offset, false);
    lmsHistory[base + 1] = view.getInt16(offset + 2, false);
    lmsHistory[base + 2] = view.getInt16(offset + 4, false);
    lmsHistory[base + 3] = view.getInt16(offset + 6, false);
    offset += 8;

    lmsWeights[base] = view.getInt16(offset, false);
    lmsWeights[base + 1] = view.getInt16(offset + 2, false);
    lmsWeights[base + 2] = view.getInt16(offset + 4, false);
    lmsWeights[base + 3] = view.getInt16(offset + 6, false);
    offset += 8;
  }

  const pcm = new Int16Array(samples * channels);

  for (let sampleIndex = 0; sampleIndex < samples; sampleIndex += QOA_SLICE_LEN) {
    const sliceLen = Math.min(QOA_SLICE_LEN, samples - sampleIndex);
    for (let c = 0; c < channels; c++) {
      let hi = view.getUint32(offset, false);
      let lo = view.getUint32(offset + 4, false);
      offset += 8;

      const sfBase = (hi >>> 28) << 3;
      hi = (hi << 4) | (lo >>> 28);
      lo = lo << 4;

      const base = c << 2;
      let h0 = lmsHistory[base];
      let h1 = lmsHistory[base + 1];
      let h2 = lmsHistory[base + 2];
      let h3 = lmsHistory[base + 3];
      let w0 = lmsWeights[base];
      let w1 = lmsWeights[base + 1];
      let w2 = lmsWeights[base + 2];
      let w3 = lmsWeights[base + 3];

      let outIdx = sampleIndex * channels + c;
      for (let k = 0; k < sliceLen; k++) {
        const quantized = hi >>> 29;
        hi = (hi << 3) | (lo >>> 29);
        lo = lo << 3;

        const predicted = Math.floor((w0 * h0 + w1 * h1 + w2 * h2 + w3 * h3) / 8192);
        const dequantized = QOA_DEQUANT_TAB[sfBase | quantized];
        let reconstructed = predicted + dequantized;
        if (reconstructed < -32768) reconstructed = -32768;
        else if (reconstructed > 32767) reconstructed = 32767;

        pcm[outIdx] = reconstructed;
        outIdx += channels;

        const delta = dequantized >> 4;
        w0 += h0 < 0 ? -delta : delta;
        w1 += h1 < 0 ? -delta : delta;
        w2 += h2 < 0 ? -delta : delta;
        w3 += h3 < 0 ? -delta : delta;

        h0 = h1;
        h1 = h2;
        h2 = h3;
        h3 = reconstructed;
      }

      lmsHistory[base] = h0;
      lmsHistory[base + 1] = h1;
      lmsHistory[base + 2] = h2;
      lmsHistory[base + 3] = h3;
      lmsWeights[base] = w0;
      lmsWeights[base + 1] = w1;
      lmsWeights[base + 2] = w2;
      lmsWeights[base + 3] = w3;
    }
  }

  return { rate, channels, samples, pcm };
}
