/// <reference types="vite/client" />

/** The selected brand profile (brands/<name>/brand.json), compiled in by Vite. */
declare const __BRAND__: {
  name: string;
  window_title: string;
  identifier: string;
  update_repo: string;
  theme: {
    dark: { primary: string; primary_contrast: string };
    light: { primary: string; primary_contrast: string };
  };
};
