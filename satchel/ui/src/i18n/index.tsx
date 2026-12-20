import { BRAND } from "../brand";
import { createContext, useCallback, useContext, useMemo, type ReactNode } from "react";
import { en } from "./en";
import { bg } from "./bg";
import { ca } from "./ca";
import { cs } from "./cs";
import { de } from "./de";
import { el } from "./el";
import { es } from "./es";
import { fi } from "./fi";
import { fr } from "./fr";
import { gl } from "./gl";
import { hi } from "./hi";
import { hr } from "./hr";
import { id } from "./id";
import { it } from "./it";
import { ja } from "./ja";
import { lt } from "./lt";
import { nl } from "./nl";
import { pl } from "./pl";
import { ptBR } from "./ptBR";
import { ro } from "./ro";
import { ru } from "./ru";
import { sk } from "./sk";
import { sr } from "./sr";
// Aliased: `tr` is taken by this module's own translate-mirror export below.
import { tr as trBundle } from "./tr";
import { uk } from "./uk";
import { zhCn } from "./zhCn";
import { usePrefs } from "../prefs";

// A deliberately small i18n layer (mirrors phoenix's I18nService + LANGUAGES +
// pipe) — no runtime dependency. Strings are dot-addressed against the bundle;
// `{name}` placeholders are filled from `vars`. English ships now; another
// language is just another bundle registered in BUNDLES.
//
// UI-1: the chosen language is persisted in satchel.json (via PrefsProvider),
// not the webview's localStorage — Satchel owns all persisted state.

export interface Language {
  code: string;
  name: string;
  nativeName: string;
}

// The full set of shipped languages — a 1:1 match of the locales phoenix-pocx
// offers (its web-wallet src/assets/locales + languages.ts), same codes, names,
// nativeNames, and order. `code` is what's persisted in satchel.json;
// `nativeName` is what the picker shows. To add a language: drop a bundle of the
// same shape next to en.ts, import it, then add an entry here and in BUNDLES.
export const LANGUAGES: Language[] = [
  { code: "en", name: "English", nativeName: "English" },
  { code: "bg", name: "Bulgarian", nativeName: "Български" },
  { code: "ca", name: "Catalan", nativeName: "Català" },
  { code: "cs", name: "Czech", nativeName: "Čeština" },
  { code: "de-de", name: "German", nativeName: "Deutsch" },
  { code: "el", name: "Greek", nativeName: "Ελληνικά" },
  { code: "es-es", name: "Spanish", nativeName: "Español" },
  { code: "fi", name: "Finnish", nativeName: "Suomi" },
  { code: "fr", name: "French", nativeName: "Français" },
  { code: "gl", name: "Galician", nativeName: "Galego" },
  { code: "hi", name: "Hindi", nativeName: "हिंदी" },
  { code: "hr", name: "Croatian", nativeName: "Hrvatski" },
  { code: "id", name: "Indonesian", nativeName: "Bahasa Indonesia" },
  { code: "it", name: "Italian", nativeName: "Italiano" },
  { code: "ja", name: "Japanese", nativeName: "日本語" },
  { code: "lt", name: "Lithuanian", nativeName: "Lietuviškai" },
  { code: "nl", name: "Dutch", nativeName: "Nederlands" },
  { code: "pl", name: "Polish", nativeName: "Polski" },
  { code: "pt-br", name: "Portuguese (Brazil)", nativeName: "Português (Brasil)" },
  { code: "ro", name: "Romanian", nativeName: "Română" },
  { code: "ru", name: "Russian", nativeName: "Русский" },
  { code: "sk", name: "Slovak", nativeName: "Slovensky" },
  { code: "sr", name: "Serbian", nativeName: "Српски" },
  { code: "tr", name: "Turkish", nativeName: "Türk" },
  { code: "uk", name: "Ukrainian", nativeName: "Yкраiнска" },
  { code: "zh-cn", name: "Chinese (Simplified)", nativeName: "中文 (simplified)" },
];

const BUNDLES: Record<string, unknown> = {
  en,
  bg,
  ca,
  cs,
  "de-de": de,
  el,
  "es-es": es,
  fi,
  fr,
  gl,
  hi,
  hr,
  id,
  it,
  ja,
  lt,
  nl,
  pl,
  "pt-br": ptBR,
  ro,
  ru,
  sk,
  sr,
  tr: trBundle,
  uk,
  "zh-cn": zhCn,
};

function lookup(bundle: unknown, key: string): string | undefined {
  let cur: unknown = bundle;
  for (const part of key.split(".")) {
    if (cur && typeof cur === "object" && part in (cur as Record<string, unknown>)) {
      cur = (cur as Record<string, unknown>)[part];
    } else {
      return undefined;
    }
  }
  return typeof cur === "string" ? cur : undefined;
}

// A brand's own wording wins over the standard text of the same language
// (brands/<name>/wording/<language>.json, see brands/README.md). The order is:
// brand wording in the active language, standard text in that language, brand
// wording in English, standard English.
function text(lang: string, key: string): string | undefined {
  return (
    BRAND.wording[lang]?.[key] ??
    lookup(BUNDLES[lang], key) ??
    BRAND.wording.en?.[key] ??
    lookup(en, key)
  );
}

// `{app}` is always the brand's product name (brands/<name>/brand.json), so
// no bundle spells the name out; every other placeholder comes from `vars`.
function fill(s: string, vars?: Record<string, string | number>): string {
  return s.replace(/\{(\w+)\}/g, (m, k) =>
    vars && k in vars ? String(vars[k]) : k === "app" ? BRAND.name : m,
  );
}

export type Translate = (key: string, vars?: Record<string, string | number>) => string;

interface I18nCtx {
  lang: string;
  setLang: (code: string) => void;
  t: Translate;
}

const Ctx = createContext<I18nCtx | null>(null);

export function I18nProvider({ children }: { children: ReactNode }) {
  const { prefs, update } = usePrefs();
  // The active language is the persisted pref, validated against shipped
  // bundles (an unknown/dropped language falls back to English).
  const lang = prefs.language in BUNDLES ? prefs.language : "en";

  const setLang = useCallback(
    (code: string) => {
      if (!(code in BUNDLES)) return;
      update({ language: code });
    },
    [update],
  );

  const t = useCallback<Translate>(
    (key, vars) => {
      const hit = text(lang, key);
      return hit === undefined ? key : fill(hit, vars);
    },
    [lang],
  );

  // Keep the module-level mirror (`tr`) in lockstep with the active language so
  // non-component code — pure helpers in format.ts / narrate.ts / identity.ts —
  // translates against the same bundle without each call site threading `t`.
  // Runs on every render (cheap); the provider sits above all consumers, so by
  // the time any helper runs during a child render `_active` is already current.
  _active = t;

  const value = useMemo(() => ({ lang, setLang, t }), [lang, setLang, t]);
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>;
}

// Module-level mirror of the active translate function, for code that can't call
// the `useT()` hook (non-component pure helpers). Defaults to the English bundle
// so it's safe before the provider mounts and in tests. I18nProvider overwrites
// it with the language-aware `t` on every render. Components should still prefer
// `useT()` (it subscribes them to re-render on a language switch); reach for
// `tr()` only from plain functions outside the React tree.
let _active: Translate = (key, vars) => {
  const hit = text("en", key);
  return hit === undefined ? key : fill(hit, vars);
};

/** Translate from non-component code (format.ts, narrate.ts, …). Mirrors `t`. */
export function tr(key: string, vars?: Record<string, string | number>): string {
  return _active(key, vars);
}

export function useI18n(): I18nCtx {
  const c = useContext(Ctx);
  if (!c) throw new Error("useI18n outside I18nProvider");
  return c;
}

/** Sugar for the common case — just the translate function. */
export function useT(): Translate {
  return useI18n().t;
}
