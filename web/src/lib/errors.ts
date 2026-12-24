/** Extracts a readable message from an unknown thrown value. */
export function errorMessage(error: unknown, fallback: string): string {
  if (error instanceof Error) {
    const text = error.message.trim()
    if (text) return text
  }
  if (typeof error === 'string') {
    const text = error.trim()
    if (text) return text
  }
  return fallback
}
