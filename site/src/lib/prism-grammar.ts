import Prism from "prismjs";

export function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#039;");
}

/**
 * Look up a Prism grammar by name. Language names come from untrusted paste
 * data, so inherited keys (`__proto__`, `constructor`) and Prism's own helper
 * functions on `Prism.languages` (`extend`, `insertBefore`, ...) are ignored.
 */
export function getPrismGrammar(language: string): Prism.Grammar | undefined {
  if (!Object.prototype.hasOwnProperty.call(Prism.languages, language)) {
    return undefined;
  }
  const grammar: unknown = Prism.languages[language];
  return typeof grammar === "object" && grammar !== null
    ? (grammar as Prism.Grammar)
    : undefined;
}
