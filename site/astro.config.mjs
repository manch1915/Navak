// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

// Supply the public origin and path prefix when deploying.
const site = process.env.SITE_URL;
const base = process.env.SITE_BASE ?? '/';

export default defineConfig({
  site,
  base,
  trailingSlash: 'always',
  integrations: [
    starlight({
      title: 'Navak',
      disable404Route: true,
      // Russian is the default for visitors who enter at the site root.
      defaultLocale: 'ru',
      locales: {
        ru: { label: 'Русский', lang: 'ru' },
        en: { label: 'English', lang: 'en' },
      },
      sidebar: [
        { label: 'Загрузка', translations: { en: 'Download' }, slug: 'download' },
        {
          label: 'Руководство',
          translations: { en: 'Guide' },
          items: [{ autogenerate: { directory: 'guide' } }],
        },
      ],
    }),
  ],
});
