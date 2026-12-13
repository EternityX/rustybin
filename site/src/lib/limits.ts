/** Server cap on stored ciphertext (base64), mirrors MAX_PASTE_CHARACTERS in src/db.rs. */
export const MAX_ENCRYPTED_BYTES = 2_000_000;

/** Paste budget, measured as estimated encrypted size in the editor and as file size on import. */
export const MAX_PASTE_BYTES = 1_250_000;

/**
 * Largest plaintext workspace bundle whose AES-GCM ciphertext (12-byte IV +
 * 16-byte tag) still fits MAX_ENCRYPTED_BYTES after base64 encoding.
 */
export const MAX_BUNDLE_SIZE = Math.floor(MAX_ENCRYPTED_BYTES / 4) * 3 - 28;
