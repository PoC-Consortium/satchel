// Real per-coin logo assets, keyed by registry coin id. btc.svg is the
// canonical orange Bitcoin mark (MIT, Jonas Schnelli); btcx.svg is the
// official "Bitcoin PoCX" coin mark with no wordmark, from pocx_marketing.
// usdt-tron.svg is a plain drawn mark (a T on the token's green), a stand-in
// until an official asset is chosen.
// CoinGlyph falls back to the generated text glyph for any id not listed here.
import btc from "./btc.svg";
import btcx from "./btcx.svg";
import usdtTron from "./usdt-tron.svg";

export const COIN_ICON: Record<string, string> = { btc, btcx, "usdt-tron": usdtTron };
