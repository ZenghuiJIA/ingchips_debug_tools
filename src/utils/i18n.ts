import { ref } from 'vue';
import zhMessages from '../locales/zh.json';
import zhTwMessages from '../locales/zh-TW.json';
import enMessages from '../locales/en.json';

export type LocaleType = 'zh' | 'zh-TW' | 'en' | (string & {});

export interface LocaleMeta {
  code: LocaleType;
  htmlLang: string;
  nativeName: string;
  flag: string;
  matchPrefixes: string[];
}

/**
 * 注册所有可用语言。新增语言只需：
 * 1. 添加 `src/locales/<code>.json`（与 zh.json key 对齐）
 * 2. 在此列表新增一条元数据
 */
export const AVAILABLE_LOCALES: LocaleMeta[] = [
  {
    code: 'zh-TW',
    htmlLang: 'zh-Hant',
    nativeName: '繁體中文',
    flag: '🇭🇰',
    matchPrefixes: ['zh-tw', 'zh-hk', 'zh-mo', 'zh-hant', 'hant'],
  },
  {
    code: 'zh',
    htmlLang: 'zh-Hans',
    nativeName: '简体中文',
    flag: '🇨🇳',
    matchPrefixes: ['zh-cn', 'zh-sg', 'zh-hans', 'zh'],
  },
  {
    code: 'en',
    htmlLang: 'en',
    nativeName: 'English',
    flag: '🇺🇸',
    matchPrefixes: ['en'],
  },
];

export const LOCALE_DISPLAY_ORDER: LocaleMeta[] = [
  AVAILABLE_LOCALES[1], // zh
  AVAILABLE_LOCALES[0], // zh-TW
  AVAILABLE_LOCALES[2], // en
  ...AVAILABLE_LOCALES.slice(3),
];

const LOCALE_STORAGE_KEY = 'ai_hil_app_locale';

// 支持 Vite 打包期自动收集所有新增的 src/locales/*.json 语言文件
const globModules =
  typeof import.meta !== 'undefined' && typeof (import.meta as any).glob === 'function'
    ? ((import.meta as any).glob('../locales/*.json', { eager: true }) as Record<
        string,
        { default?: Record<string, string> } | Record<string, string>
      >)
    : {};

const loadedMessages: Record<string, Record<string, string>> = {
  zh: zhMessages,
  'zh-TW': zhTwMessages,
  en: enMessages,
};

for (const [filePath, mod] of Object.entries(globModules)) {
  const match = filePath.match(/\/([^/]+)\.json$/);
  if (!match) continue;
  const code = match[1];
  const data = (mod && typeof mod === 'object' && 'default' in mod ? mod.default : mod) as
    | Record<string, string>
    | undefined;
  if (data && typeof data === 'object') {
    loadedMessages[code] = data;
  }
}

export const messages: Record<string, Record<string, string>> = loadedMessages;

function isSupportedLocale(code: string | null | undefined): code is LocaleType {
  return Boolean(code && code in messages);
}

export function detectSystemLocale(): LocaleType {
  if (typeof navigator !== 'undefined' && navigator.language) {
    const lang = navigator.language.toLowerCase();
    for (const meta of AVAILABLE_LOCALES) {
      if (meta.matchPrefixes.some((prefix) => lang.startsWith(prefix) || lang.includes(prefix))) {
        if (isSupportedLocale(meta.code)) {
          return meta.code;
        }
      }
    }
    return isSupportedLocale('en') ? 'en' : 'zh';
  }
  return 'zh';
}

function detectInitialLocale(): LocaleType {
  if (typeof localStorage !== 'undefined') {
    const saved = localStorage.getItem(LOCALE_STORAGE_KEY);
    if (isSupportedLocale(saved)) {
      return saved;
    }
  }
  return detectSystemLocale();
}

function syncDocumentLang(lang: LocaleType) {
  if (typeof document === 'undefined') return;
  const meta = AVAILABLE_LOCALES.find((item) => item.code === lang);
  document.documentElement.lang = meta ? meta.htmlLang : String(lang);
}

export const currentLocale = ref<LocaleType>(detectInitialLocale());
syncDocumentLang(currentLocale.value);

export function setLocale(lang: LocaleType) {
  const next: LocaleType = isSupportedLocale(lang) ? lang : 'en';
  currentLocale.value = next;
  if (typeof localStorage !== 'undefined') {
    localStorage.setItem(LOCALE_STORAGE_KEY, next);
  }
  syncDocumentLang(next);
}

export function t(key: string, params?: Record<string, string | number>): string {
  const dict = messages[currentLocale.value] || messages.en || messages.zh;
  let text = dict?.[key];
  if (text === undefined) text = messages.en?.[key];
  if (text === undefined) text = messages.zh?.[key];
  if (text === undefined) {
    text = params?.default !== undefined ? String(params.default) : key;
  }
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      if (k === 'default') continue;
      text = text.replace(new RegExp(`\\{${k}\\}`, 'g'), String(v));
    }
  }
  return text;
}
