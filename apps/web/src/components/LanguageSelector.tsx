"use client";

import * as React from "react";
import { Languages } from "lucide-react";
import {
  DEFAULT_LOCALE,
  LOCALES,
  LOCALE_DESCRIPTORS,
  LOCALE_STORAGE_KEY,
  isLocale,
  negotiateLocale,
  translate,
  type Locale,
  type MessageVars,
} from "@/locales";

/**
 * Dashboard localization: context provider, `useTranslation` hook, and the
 * header language selector.
 *
 * The provider is deliberately dependency-free. It keeps the active locale in
 * React state, restores an explicit choice from `localStorage`, otherwise
 * negotiates one from the browser's preferences, and mirrors the result onto
 * `<html lang>` so assistive technology announces content in the right
 * language.
 *
 * Rendering is stable between server and client: the first paint always uses
 * `initialLocale` (English by default), and any stored or negotiated locale is
 * applied in an effect. That avoids a hydration mismatch, since the server
 * cannot know what the visitor picked on a previous visit.
 */

/** Value exposed by {@link LanguageProvider}. */
export interface I18nContextValue {
  /** Active locale code. */
  locale: Locale;
  /** Switches locale and persists the choice. */
  setLocale: (locale: Locale) => void;
  /** Resolves a dot-separated message key in the active locale. */
  t: (key: string, vars?: MessageVars) => string;
}

const I18nContext = React.createContext<I18nContextValue | null>(null);

/**
 * Reads the visitor's previously chosen locale.
 *
 * @returns The stored locale, or `null` when absent, invalid, or when
 *   `localStorage` is unavailable (Safari private mode, SSR).
 */
export function readStoredLocale(): Locale | null {
  if (typeof window === "undefined") {
    return null;
  }
  try {
    const stored = window.localStorage.getItem(LOCALE_STORAGE_KEY);
    return isLocale(stored) ? stored : null;
  } catch {
    return null;
  }
}

/**
 * Persists a locale choice, ignoring storage failures.
 *
 * A browser that refuses storage must not break language switching, so the
 * choice simply does not survive a reload.
 *
 * @param locale - Locale to remember.
 */
export function storeLocale(locale: Locale): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(LOCALE_STORAGE_KEY, locale);
  } catch {
    // Storage is unavailable; the in-memory choice still applies.
  }
}

/**
 * Resolves the locale to use on the client: an explicit stored choice wins,
 * then the browser's ordered language preferences.
 *
 * @returns The locale to activate after hydration.
 */
export function resolveClientLocale(): Locale {
  const stored = readStoredLocale();
  if (stored) {
    return stored;
  }
  if (typeof navigator === "undefined") {
    return DEFAULT_LOCALE;
  }
  const preferences =
    navigator.languages && navigator.languages.length > 0
      ? navigator.languages
      : navigator.language
        ? [navigator.language]
        : [];
  return negotiateLocale(preferences);
}

/**
 * Active locale, shared across every provider instance in the tab.
 *
 * Held outside React so it can be read through `useSyncExternalStore`: the
 * server and the hydrating client both read {@link getServerLocaleSnapshot},
 * and React switches to the stored or negotiated locale right after hydration
 * without a mismatch and without a setState-in-effect cascade.
 */
let activeLocale: Locale | null = null;

/** Subscribers notified when {@link setActiveLocale} changes the locale. */
const localeListeners = new Set<() => void>();

/**
 * Reads the active locale on the client, resolving it on first access.
 *
 * @returns The stored choice, the negotiated browser locale, or the default.
 */
export function getLocaleSnapshot(): Locale {
  if (activeLocale === null) {
    activeLocale = resolveClientLocale();
  }
  return activeLocale;
}

/**
 * Locale used while rendering on the server and during hydration.
 *
 * The server cannot know what the visitor picked previously, so it always
 * renders the fallback locale.
 *
 * @returns {@link DEFAULT_LOCALE}.
 */
export function getServerLocaleSnapshot(): Locale {
  return DEFAULT_LOCALE;
}

/**
 * Switches the active locale and notifies every subscriber.
 *
 * @param locale - Locale to activate; unsupported values are ignored.
 */
export function setActiveLocale(locale: Locale): void {
  if (!isLocale(locale) || activeLocale === locale) {
    return;
  }
  activeLocale = locale;
  storeLocale(locale);
  for (const listener of localeListeners) {
    listener();
  }
}

/**
 * Subscribes to locale changes, including those made in another tab.
 *
 * @param listener - Called after the active locale changes.
 * @returns An unsubscribe function.
 */
export function subscribeToLocale(listener: () => void): () => void {
  localeListeners.add(listener);
  const onStorage = (event: StorageEvent): void => {
    if (event.key !== LOCALE_STORAGE_KEY || !isLocale(event.newValue)) {
      return;
    }
    if (activeLocale !== event.newValue) {
      activeLocale = event.newValue;
      for (const subscriber of localeListeners) {
        subscriber();
      }
    }
  };
  if (typeof window !== "undefined") {
    window.addEventListener("storage", onStorage);
  }
  return () => {
    localeListeners.delete(listener);
    if (typeof window !== "undefined") {
      window.removeEventListener("storage", onStorage);
    }
  };
}

/** Props for {@link LanguageProvider}. */
export interface LanguageProviderProps {
  /** Subtree that may call {@link useTranslation}. */
  children?: React.ReactNode;
  /**
   * Locale to render when {@link LanguageProviderProps.detectLocale} is false.
   * Defaults to {@link DEFAULT_LOCALE}.
   */
  initialLocale?: Locale;
  /**
   * Reads the stored choice and the browser's preferences. Pass `false` to pin
   * the subtree to `initialLocale`, which is what the tests and any caller that
   * already knows the locale want.
   */
  detectLocale?: boolean;
}

/**
 * Provides the active locale and translator to the subtree.
 *
 * @param props - Children plus optional initial locale and detection switch.
 * @returns The provider element.
 */
export function LanguageProvider({
  children,
  initialLocale = DEFAULT_LOCALE,
  detectLocale = true,
}: LanguageProviderProps): React.JSX.Element {
  // Both hooks run on every render because hook order must stay stable; only
  // the value of `detectLocale` decides which one is read.
  const detected = React.useSyncExternalStore(
    subscribeToLocale,
    getLocaleSnapshot,
    getServerLocaleSnapshot
  );
  const [pinned, setPinned] = React.useState<Locale>(initialLocale);
  const locale = detectLocale ? detected : pinned;

  React.useEffect(() => {
    if (typeof document !== "undefined") {
      document.documentElement.lang = locale;
    }
  }, [locale]);

  const setLocale = React.useCallback(
    (next: Locale) => {
      if (!isLocale(next)) {
        return;
      }
      if (detectLocale) {
        setActiveLocale(next);
      } else {
        setPinned(next);
      }
    },
    [detectLocale]
  );

  const value = React.useMemo<I18nContextValue>(
    () => ({
      locale,
      setLocale,
      t: (key: string, vars?: MessageVars) => translate(locale, key, vars),
    }),
    [locale, setLocale]
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

/**
 * Reads the localization context.
 *
 * Falls back to {@link DEFAULT_LOCALE} with a no-op `setLocale` when no
 * provider is mounted, so an isolated component render (a test, a Storybook
 * story) still produces English copy instead of crashing.
 *
 * @returns The active locale, a setter, and the translator.
 */
export function useTranslation(): I18nContextValue {
  const context = React.useContext(I18nContext);
  if (context) {
    return context;
  }
  return {
    locale: DEFAULT_LOCALE,
    setLocale: () => {},
    t: (key: string, vars?: MessageVars) =>
      translate(DEFAULT_LOCALE, key, vars),
  };
}

/** Props for {@link TranslatedText}. */
export interface TranslatedTextProps {
  /** Dot-separated message key to resolve in the active locale. */
  messageKey: string;
  /** Values for any `{placeholder}` tokens in the message. */
  vars?: MessageVars;
}

/**
 * Renders one translated message as text.
 *
 * Server components cannot call {@link useTranslation}, so this is how a
 * server-rendered element (the skip link in the root layout, for instance)
 * gets copy that follows the active locale.
 *
 * @param props - Message key and optional interpolation values.
 * @returns The resolved message as a text node.
 */
export function TranslatedText({
  messageKey,
  vars,
}: TranslatedTextProps): React.JSX.Element {
  const { t } = useTranslation();
  return <>{t(messageKey, vars)}</>;
}

/** Props for {@link LanguageSelector}. */
export interface LanguageSelectorProps {
  /** Extra classes for the wrapper, for header-specific spacing. */
  className?: string;
  /** Renders the visible `Language` label next to the control. */
  showLabel?: boolean;
  /** DOM id of the `<select>`; override when more than one is on a page. */
  id?: string;
}

/**
 * Header dropdown that switches the dashboard language.
 *
 * Uses a native `<select>`: it is keyboard accessible and screen-reader
 * friendly without custom listbox code, and it gets the platform's own picker
 * on mobile. Each option is labelled in its own language, which is what a
 * speaker scanning the list recognises.
 *
 * @param props - Styling, label visibility, and id overrides.
 * @returns The selector element.
 */
export function LanguageSelector({
  className = "",
  showLabel = false,
  id = "language-selector",
}: LanguageSelectorProps = {}): React.JSX.Element {
  const { locale, setLocale, t } = useTranslation();
  const label = t("locale.label");

  return (
    <div className={`flex items-center gap-2 ${className}`.trim()}>
      <Languages
        className="w-4 h-4 text-muted-foreground shrink-0"
        aria-hidden="true"
      />
      <label
        htmlFor={id}
        className={
          showLabel
            ? "text-xs font-semibold text-muted-foreground uppercase tracking-wider"
            : "sr-only"
        }
      >
        {label}
      </label>
      <select
        id={id}
        value={locale}
        aria-label={`${label}: ${t("locale.selectorHint")}`}
        onChange={(event) => {
          const next = event.target.value;
          if (isLocale(next)) {
            setLocale(next);
          }
        }}
        className="min-h-12 rounded-xl border border-border bg-input px-2 py-2 text-xs font-medium text-foreground transition-colors hover:bg-muted focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary"
      >
        {LOCALES.map((code) => (
          <option key={code} value={code} lang={code}>
            {LOCALE_DESCRIPTORS[code].nativeName}
          </option>
        ))}
      </select>
    </div>
  );
}
