// The brand this build wears ("one network, many faces"). The values come from
// brands/<SATCHEL_BRAND>/brand.json at build time; see brands/README.md.
export const BRAND = __BRAND__;

const HIDDEN = new Set(BRAND.hidden_coins);
/** Whether this face shows the coin. A brand may leave out shipped coins; the
 *  engine and the network still know them. */
export const showsCoin = (id: string): boolean => !HIDDEN.has(id);
