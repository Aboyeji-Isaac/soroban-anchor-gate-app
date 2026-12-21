# Dashboard translations

Every user-facing string in the dashboard lives in a JSON dictionary here, one
file per supported locale:

| File | Locale | Corridor |
| :--- | :--- | :--- |
| `en.json` | English | fallback locale |
| `es.json` | Spanish | LatAm / Spain |
| `pt.json` | Portuguese | Brazil / Portugal |
| `fr.json` | French | France / West Africa |

`index.ts` is the only module that reads them. It exposes the supported-locale
list, display metadata for the selector, and `translate(locale, key, vars)`.
React components reach it through `useTranslation()` from
`@/components/LanguageSelector`.

## Adding a string

1. Add the key to `en.json`, nested by feature area (`dashboard.tabs.create`).
2. Add the **same key** to `es.json`, `pt.json` and `fr.json`.
3. Use it: `const { t } = useTranslation(); t("dashboard.tabs.create")`.

`src/lib/i18n.test.ts` fails the build if the four files drift apart, if a
message is blank, or if a translation changes the `{placeholder}` tokens, so a
forgotten locale is caught in CI rather than by a user.

## Placeholders

Messages interpolate `{name}` tokens:

```jsonc
// en.json
"contractFee": "Contract Fee: {bps} BPS ({percent}%)"
```

```ts
t("dashboard.contractFee", { bps: 200, percent: "2.0" });
```

Every locale must use the same token names. A token with no matching variable is
left in the output on purpose, so the omission is visible in review.

## Adding a locale

1. Copy `en.json` to `<code>.json` and translate every value.
2. Add the code to `LOCALES` and a `LOCALE_DESCRIPTORS` entry (native name plus
   English name) in `index.ts`.
3. Import the file into `DICTIONARIES`.

The selector, the `<html lang>` attribute, and browser-preference negotiation
all read those lists, so nothing else needs changing.
