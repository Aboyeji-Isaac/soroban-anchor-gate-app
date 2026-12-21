/**
 * Locale registry and message resolution for the dashboard.
 *
 * The dashboard serves four cross-border remittance corridors, so every piece
 * of UI copy lives in a JSON dictionary rather than inline in a component. This
 * module holds the dictionaries, the supported-locale list, and the pure
 * functions that turn a dot-separated key plus a locale into a display string.
 * It has no React or browser dependency, so it can be unit tested directly and
 * used from both server and client components.
 */

import en from "./en.json";
import es from "./es.json";
import pt from "./pt.json";
import fr from "./fr.json";

/**
 * Supported locale codes, in the order the language selector lists them.
 *
 * English first because it is the fallback; the rest cover the Spanish,
 * Portuguese, and French remittance corridors.
 */
export const LOCALES = ["en", "es", "pt", "fr"] as const;

/** A locale code this dashboard ships a dictionary for. */
export type Locale = (typeof LOCALES)[number];

/** Locale used when none is stored and the browser asks for something else. */
export const DEFAULT_LOCALE: Locale = "en";

/** `localStorage` key holding the visitor's explicit language choice. */
export const LOCALE_STORAGE_KEY = "soroban-anchor-gate.locale";

/** A translation dictionary: nested objects whose leaves are message strings. */
export interface MessageTree {
  [key: string]: string | MessageTree;
}

/** How each locale is presented in the selector. */
export interface LocaleDescriptor {
  /** Locale code, matching the `lang` attribute written to `<html>`. */
  code: Locale;
  /** Name in that locale, which is what a speaker of it recognises. */
  nativeName: string;
  /** Name in English, for `aria-label`s and developer-facing logs. */
  englishName: string;
}

/** Display metadata for every supported locale. */
export const LOCALE_DESCRIPTORS: Readonly<Record<Locale, LocaleDescriptor>> = {
  en: { code: "en", nativeName: "English", englishName: "English" },
  es: { code: "es", nativeName: "Español", englishName: "Spanish" },
  pt: { code: "pt", nativeName: "Português", englishName: "Portuguese" },
  fr: { code: "fr", nativeName: "Français", englishName: "French" },
};

/** Raw dictionaries, keyed by locale. */
export const DICTIONARIES: Readonly<Record<Locale, MessageTree>> = {
  en: en as MessageTree,
  es: es as MessageTree,
  pt: pt as MessageTree,
  fr: fr as MessageTree,
};

/** Values substituted into `{placeholder}` tokens. */
export type MessageVars = Readonly<Record<string, string | number>>;

/**
 * Flattens a nested dictionary into dot-separated keys.
 *
 * `{ nav: { create: "Create" } }` becomes `{ "nav.create": "Create" }`, which
 * is the form the lookup and the key-parity test both work with.
 *
 * @param tree - Dictionary to flatten.
 * @param prefix - Key prefix used while recursing; omit at the call site.
 * @returns A flat map of dot-separated key to message string.
 */
export function flattenMessages(
  tree: MessageTree,
  prefix = ""
): Record<string, string> {
  const flat: Record<string, string> = {};
  for (const [key, value] of Object.entries(tree)) {
    const path = prefix ? `${prefix}.${key}` : key;
    if (typeof value === "string") {
      flat[path] = value;
    } else {
      Object.assign(flat, flattenMessages(value, path));
    }
  }
  return flat;
}

/** Flattened dictionaries, built once at module load. */
const FLAT_DICTIONARIES: Readonly<Record<Locale, Record<string, string>>> =
  Object.fromEntries(
    LOCALES.map((locale) => [locale, flattenMessages(DICTIONARIES[locale])])
  ) as Record<Locale, Record<string, string>>;

/**
 * Returns the flattened dictionary for a locale.
 *
 * @param locale - Locale to read.
 * @returns Dot-separated key to message string.
 */
export function getFlatDictionary(locale: Locale): Record<string, string> {
  return FLAT_DICTIONARIES[locale];
}

/** Every message key the dashboard knows about, sorted. */
export const MESSAGE_KEYS: readonly string[] = Object.keys(
  FLAT_DICTIONARIES[DEFAULT_LOCALE]
).sort();

/**
 * Narrows an arbitrary value to a supported locale code.
 *
 * @param value - Candidate read from storage, a URL, or a browser preference.
 * @returns True when the dashboard ships a dictionary for it.
 */
export function isLocale(value: unknown): value is Locale {
  return (
    typeof value === "string" && (LOCALES as readonly string[]).includes(value)
  );
}

/**
 * Substitutes `{placeholder}` tokens in a message.
 *
 * Tokens without a matching variable are left in place so that a missing
 * variable is visible during review instead of silently rendering an empty
 * string.
 *
 * @param template - Message containing zero or more `{placeholder}` tokens.
 * @param vars - Values to substitute.
 * @returns The interpolated message.
 */
export function interpolate(template: string, vars?: MessageVars): string {
  if (!vars) {
    return template;
  }
  return template.replace(/\{(\w+)\}/g, (token, name: string) => {
    const value = vars[name];
    return value === undefined ? token : String(value);
  });
}

/**
 * Resolves a message key for a locale.
 *
 * Falls back to {@link DEFAULT_LOCALE} when a locale is missing the key, and to
 * the key itself when no dictionary has it. Returning the key keeps a missing
 * translation obvious in the UI without throwing in front of a user mid-flow.
 *
 * @param locale - Locale to read first.
 * @param key - Dot-separated message key, e.g. `nav.create`.
 * @param vars - Values for any `{placeholder}` tokens.
 * @returns The translated and interpolated message, or `key` if unknown.
 */
export function translate(
  locale: Locale,
  key: string,
  vars?: MessageVars
): string {
  const template =
    FLAT_DICTIONARIES[locale]?.[key] ??
    FLAT_DICTIONARIES[DEFAULT_LOCALE][key] ??
    key;
  return interpolate(template, vars);
}

/**
 * Picks the best supported locale for an ordered list of preferences.
 *
 * Accepts the values `navigator.languages` yields, so region subtags are
 * matched on their primary subtag: `pt-BR` selects `pt`. Comparison is
 * case-insensitive, and an exact match anywhere in the list wins over a
 * primary-subtag match later in it.
 *
 * @param preferred - Ordered locale preferences, most preferred first.
 * @returns The best supported locale, or {@link DEFAULT_LOCALE}.
 */
export function negotiateLocale(
  preferred: readonly string[] | undefined | null
): Locale {
  if (!preferred) {
    return DEFAULT_LOCALE;
  }
  for (const candidate of preferred) {
    if (typeof candidate !== "string") {
      continue;
    }
    const normalized = candidate.trim().toLowerCase();
    if (isLocale(normalized)) {
      return normalized;
    }
    const primary = normalized.split("-")[0];
    if (isLocale(primary)) {
      return primary;
    }
  }
  return DEFAULT_LOCALE;
}
