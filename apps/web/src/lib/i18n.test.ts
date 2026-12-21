import assert from "node:assert";
import { describe, test } from "node:test";
import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  DEFAULT_LOCALE,
  DICTIONARIES,
  LOCALES,
  LOCALE_DESCRIPTORS,
  LOCALE_STORAGE_KEY,
  MESSAGE_KEYS,
  flattenMessages,
  getFlatDictionary,
  interpolate,
  isLocale,
  negotiateLocale,
  translate,
  type Locale,
} from "@/locales";
import {
  LanguageProvider,
  LanguageSelector,
  TranslatedText,
  useTranslation,
  type LanguageSelectorProps,
} from "@/components/LanguageSelector";

/** Renders a tree to static markup, as the other component tests do. */
const render = (node: React.ReactElement): string =>
  renderToStaticMarkup(node);

/**
 * True when the `<option>` for `locale` carries `selected`. Matches on the
 * whole tag because React does not guarantee attribute order.
 */
const isOptionSelected = (html: string, locale: string): boolean => {
  const tag = html.match(new RegExp(`<option[^>]*value="${locale}"[^>]*>`));
  return tag !== null && tag[0].includes("selected");
};

describe("translation dictionaries", () => {
  test("ships a dictionary for English, Spanish, Portuguese and French", () => {
    assert.deepStrictEqual([...LOCALES], ["en", "es", "pt", "fr"]);
    for (const locale of LOCALES) {
      assert.ok(DICTIONARIES[locale], `missing dictionary for ${locale}`);
      assert.strictEqual(LOCALE_DESCRIPTORS[locale].code, locale);
      assert.ok(LOCALE_DESCRIPTORS[locale].nativeName.length > 0);
      assert.ok(LOCALE_DESCRIPTORS[locale].englishName.length > 0);
    }
  });

  // The acceptance criterion for this framework: every locale must define
  // every key, or a visitor silently falls back to English mid-screen.
  test("every locale defines exactly the same keys", () => {
    const expected = new Set(MESSAGE_KEYS);
    assert.ok(expected.size > 0, "the English dictionary must not be empty");
    for (const locale of LOCALES) {
      const actual = new Set(Object.keys(getFlatDictionary(locale)));
      const missing = [...expected].filter((key) => !actual.has(key)).sort();
      const extra = [...actual].filter((key) => !expected.has(key)).sort();
      assert.deepStrictEqual(
        missing,
        [],
        `${locale}.json is missing keys: ${missing.join(", ")}`
      );
      assert.deepStrictEqual(
        extra,
        [],
        `${locale}.json has keys absent from ${DEFAULT_LOCALE}.json: ${extra.join(", ")}`
      );
    }
  });

  test("no message is blank or left untranslated as a bare key", () => {
    for (const locale of LOCALES) {
      for (const [key, value] of Object.entries(getFlatDictionary(locale))) {
        assert.strictEqual(
          typeof value,
          "string",
          `${locale}.json:${key} must be a string`
        );
        assert.ok(value.trim().length > 0, `${locale}.json:${key} is blank`);
        assert.notStrictEqual(
          value,
          key,
          `${locale}.json:${key} is still the raw key`
        );
      }
    }
  });

  test("every locale uses the same placeholder tokens as English", () => {
    const tokensOf = (message: string): string[] =>
      [...message.matchAll(/\{(\w+)\}/g)].map((match) => match[1]).sort();
    const base = getFlatDictionary(DEFAULT_LOCALE);
    for (const locale of LOCALES) {
      if (locale === DEFAULT_LOCALE) continue;
      const dictionary = getFlatDictionary(locale);
      for (const key of MESSAGE_KEYS) {
        assert.deepStrictEqual(
          tokensOf(dictionary[key]),
          tokensOf(base[key]),
          `${locale}.json:${key} has different placeholders`
        );
      }
    }
  });

  test("non-English dictionaries actually differ from English", () => {
    const base = getFlatDictionary(DEFAULT_LOCALE);
    for (const locale of LOCALES) {
      if (locale === DEFAULT_LOCALE) continue;
      const dictionary = getFlatDictionary(locale);
      const translated = MESSAGE_KEYS.filter(
        (key) => dictionary[key] !== base[key]
      );
      assert.ok(
        translated.length > MESSAGE_KEYS.length / 2,
        `${locale}.json mostly repeats the English copy`
      );
    }
  });
});

describe("flattenMessages", () => {
  test("flattens nested objects to dot-separated keys", () => {
    assert.deepStrictEqual(
      flattenMessages({
        nav: { create: "Create", nested: { deep: "Deep" } },
        top: "Top",
      }),
      { "nav.create": "Create", "nav.nested.deep": "Deep", top: "Top" }
    );
  });

  test("returns an empty map for an empty tree", () => {
    assert.deepStrictEqual(flattenMessages({}), {});
    assert.deepStrictEqual(flattenMessages({ empty: {} }), {});
  });
});

describe("interpolate", () => {
  test("substitutes named placeholders", () => {
    assert.strictEqual(
      interpolate("Fee: {bps} BPS ({percent}%)", { bps: 200, percent: "2.0" }),
      "Fee: 200 BPS (2.0%)"
    );
  });

  test("leaves the template untouched when no vars are given", () => {
    assert.strictEqual(interpolate("Wallet {address}"), "Wallet {address}");
  });

  test("keeps tokens that have no matching variable", () => {
    assert.strictEqual(
      interpolate("{a} and {b}", { a: "one" }),
      "one and {b}"
    );
  });

  test("substitutes a repeated token everywhere it appears", () => {
    assert.strictEqual(interpolate("{x}-{x}", { x: 7 }), "7-7");
  });
});

describe("isLocale", () => {
  test("accepts supported codes and rejects everything else", () => {
    for (const locale of LOCALES) {
      assert.strictEqual(isLocale(locale), true);
    }
    for (const value of ["de", "EN", "pt-BR", "", null, undefined, 1, {}]) {
      assert.strictEqual(isLocale(value), false, `accepted ${String(value)}`);
    }
  });
});

describe("translate", () => {
  test("returns locale-specific copy", () => {
    assert.strictEqual(translate("en", "nav.disputes"), "Disputes");
    assert.strictEqual(translate("es", "nav.disputes"), "Disputas");
    assert.strictEqual(translate("pt", "nav.disputes"), "Disputas");
    assert.strictEqual(translate("fr", "nav.disputes"), "Litiges");
  });

  test("interpolates variables in every locale", () => {
    for (const locale of LOCALES) {
      const message = translate(locale, "wallet.connected", {
        address: "GABC...WXYZ",
      });
      assert.ok(
        message.includes("GABC...WXYZ"),
        `${locale} did not interpolate the address`
      );
      assert.ok(!message.includes("{address}"));
    }
  });

  test("falls back to the key when it is unknown in every dictionary", () => {
    assert.strictEqual(translate("es", "nope.missing"), "nope.missing");
  });

  test("falls back to English for a locale that is missing a key", () => {
    // `translate` reads the shipped dictionaries, so exercise the fallback via
    // a locale code outside the registry, which is what a stale stored value
    // or a hand-edited query parameter looks like at runtime.
    const unknown = "de" as unknown as Locale;
    assert.strictEqual(translate(unknown, "nav.disputes"), "Disputes");
  });
});

describe("negotiateLocale", () => {
  test("matches an exact code", () => {
    assert.strictEqual(negotiateLocale(["fr"]), "fr");
  });

  test("matches a region subtag on its primary subtag", () => {
    assert.strictEqual(negotiateLocale(["pt-BR"]), "pt");
    assert.strictEqual(negotiateLocale(["es-419", "en-US"]), "es");
  });

  test("ignores case and surrounding whitespace", () => {
    assert.strictEqual(negotiateLocale([" FR-CA "]), "fr");
  });

  test("honours preference order and skips unsupported entries", () => {
    assert.strictEqual(negotiateLocale(["de", "ja", "pt"]), "pt");
  });

  test("falls back to the default locale", () => {
    assert.strictEqual(negotiateLocale([]), DEFAULT_LOCALE);
    assert.strictEqual(negotiateLocale(["de", "ja"]), DEFAULT_LOCALE);
    assert.strictEqual(negotiateLocale(undefined), DEFAULT_LOCALE);
    assert.strictEqual(negotiateLocale(null), DEFAULT_LOCALE);
  });

  test("ignores non-string entries without throwing", () => {
    const preferences = [null, 42, "fr"] as unknown as readonly string[];
    assert.strictEqual(negotiateLocale(preferences), "fr");
  });
});

describe("LanguageSelector", () => {
  test("renders one option per locale, labelled in that language", () => {
    const html = render(React.createElement(LanguageSelector));
    for (const locale of LOCALES) {
      assert.ok(
        html.includes(`value="${locale}"`),
        `no option for ${locale}`
      );
      assert.ok(
        html.includes(LOCALE_DESCRIPTORS[locale].nativeName),
        `missing native name for ${locale}`
      );
    }
    assert.strictEqual([...html.matchAll(/<option /g)].length, LOCALES.length);
  });

  test("is a labelled form control with the default locale selected", () => {
    const html = render(React.createElement(LanguageSelector));
    assert.ok(html.includes('id="language-selector"'));
    assert.ok(html.includes('for="language-selector"'));
    assert.ok(html.includes("aria-label="));
    assert.ok(isOptionSelected(html, DEFAULT_LOCALE));
  });

  test("hides the text label unless asked to show it", () => {
    assert.ok(render(React.createElement(LanguageSelector)).includes("sr-only"));
    const shown = render(
      React.createElement<LanguageSelectorProps>(LanguageSelector, {
      showLabel: true,
    })
    );
    assert.ok(!shown.includes("sr-only"));
    assert.ok(shown.includes("Language"));
  });

  test("accepts an id override so several can coexist", () => {
    const html = render(
      React.createElement<LanguageSelectorProps>(LanguageSelector, {
        id: "footer-language",
      })
    );
    assert.ok(html.includes('id="footer-language"'));
    assert.ok(html.includes('for="footer-language"'));
  });

  test("labels itself in the locale the provider supplies", () => {
    const html = render(
      React.createElement(
        LanguageProvider,
        { initialLocale: "fr", detectLocale: false },
        React.createElement<LanguageSelectorProps>(LanguageSelector, {
      showLabel: true,
    })
      )
    );
    assert.ok(html.includes("Langue"));
    assert.ok(isOptionSelected(html, "fr"));
  });
});

describe("LanguageProvider and useTranslation", () => {
  /** Test component that prints one translated key. */
  function Probe({ messageKey }: { messageKey: string }): React.JSX.Element {
    const { locale, t } = useTranslation();
    return React.createElement("span", { "data-locale": locale }, t(messageKey));
  }

  test("supplies the initial locale to the subtree", () => {
    for (const locale of LOCALES) {
      const html = render(
        React.createElement(
          LanguageProvider,
          { initialLocale: locale, detectLocale: false },
          React.createElement(Probe, { messageKey: "nav.dashboard" })
        )
      );
      assert.ok(html.includes(`data-locale="${locale}"`));
      assert.ok(html.includes(translate(locale, "nav.dashboard")));
    }
  });

  test("useTranslation falls back to English with no provider mounted", () => {
    const html = render(React.createElement(Probe, { messageKey: "nav.create" }));
    assert.ok(html.includes(`data-locale="${DEFAULT_LOCALE}"`));
    assert.ok(html.includes("Create Escrow"));
  });

  test("TranslatedText renders a translated string with no wrapper element", () => {
    const html = render(
      React.createElement(
        LanguageProvider,
        { initialLocale: "es", detectLocale: false },
        React.createElement(TranslatedText, { messageKey: "app.skipToContent" })
      )
    );
    assert.strictEqual(html, "Saltar al contenido principal");
  });

  test("TranslatedText interpolates variables", () => {
    const html = render(
      React.createElement(TranslatedText, {
        messageKey: "wallet.connected",
        vars: { address: "GABC...WXYZ" },
      })
    );
    assert.strictEqual(html, "Connected wallet GABC...WXYZ");
  });

  test("exposes a stable storage key for the persisted choice", () => {
    assert.strictEqual(LOCALE_STORAGE_KEY, "soroban-anchor-gate.locale");
  });
});
