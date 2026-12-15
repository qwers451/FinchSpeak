/**
 * Legacy flags + access unit, or version 1 (high flag bit, version, little-endian
 * acknowledgement ticket and source timestamp in ms, followed by H.264).
 */
export function parseVideoChunk(message: unknown): { isKey: boolean; ticket?: number; timestamp?: number; data: Uint8Array } | null {
  let bytes: Uint8Array;
  if (message instanceof ArrayBuffer) {
    bytes = new Uint8Array(message);
  } else if (ArrayBuffer.isView(message)) {
    bytes = new Uint8Array(message.buffer, message.byteOffset, message.byteLength);
  } else if (Array.isArray(message) && message.every((value) => typeof value === 'number')) {
    bytes = Uint8Array.from(message);
  } else {
    return null;
  }
  if (bytes.length < 2) return null;
  if (bytes[0] & 0x80) {
    if (bytes.length <= 10 || bytes[1] !== 1) return null;
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    return { isKey: !!(bytes[0] & 1), ticket: view.getUint32(2, true), timestamp: view.getUint32(6, true), data: bytes.subarray(10) };
  }
  return { isKey: (bytes[0] & 1) === 1, data: bytes.subarray(1) };
}
