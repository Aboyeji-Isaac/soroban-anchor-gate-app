import type { Metadata } from "next";
import "./globals.css";
import { ToastContainer } from "@/components/ui/Toast";
import {
  LanguageProvider,
  TranslatedText,
} from "@/components/LanguageSelector";
import { DEFAULT_LOCALE, translate } from "@/locales";

export const metadata: Metadata = {
  title: translate(DEFAULT_LOCALE, "app.title"),
  description: translate(DEFAULT_LOCALE, "app.description"),
};

export default function RootLayout({
  children,
}: Readonly<{
  children: React.ReactNode;
}>) {
  return (
    // `lang` starts at the fallback locale and LanguageProvider updates it
    // once the visitor's stored or negotiated locale is known.
    <html lang={DEFAULT_LOCALE} className="h-full antialiased font-sans">
      <body className="min-h-full flex flex-col">
        <LanguageProvider>
          <a
            href="#main-content"
            className="sr-only focus:not-sr-only focus:fixed focus:top-4 focus:left-4 focus:z-[100] focus:rounded-xl focus:bg-primary focus:px-4 focus:py-2.5 focus:text-sm focus:font-semibold focus:text-primary-foreground focus:shadow-lg focus:outline-none focus:ring-2 focus:ring-primary"
          >
            <TranslatedText messageKey="app.skipToContent" />
          </a>
          {children}
        </LanguageProvider>
        <ToastContainer />
      </body>
    </html>
  );
}
