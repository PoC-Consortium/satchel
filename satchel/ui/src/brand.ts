// The brand this build wears ("one network, many faces"). The values come from
// brands/<SATCHEL_BRAND>/brand.json at build time; see brands/README.md.
export const BRAND = __BRAND__;

const HIDDEN = new Set(BRAND.hidden_coins);

// The user's expert option (Settings, `UiPrefs.all_coins`): show every shipped
// coin whatever the brand lists. A module-level mirror so plain helpers can
// read it without a hook (same pattern as `_active` in i18n); PrefsProvider
// keeps it in step with the persisted preference.
let _allCoins = false;
export function setShowAllCoins(on: boolean): void {
  _allCoins = on;
}

/** Whether this face shows the coin. A brand may leave out shipped coins; the
 *  engine and the network still know them, and the user can show them all
 *  with the expert option. */
export const showsCoin = (id: string): boolean => _allCoins || !HIDDEN.has(id);
