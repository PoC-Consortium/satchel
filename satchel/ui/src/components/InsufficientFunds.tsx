import { useEffect, useState } from "react";
import { Alert, Box, Typography } from "@mui/material";
import { useApp } from "../AppContext";
import { useConfirmDisable } from "../ui/ConfirmProvider";
import { useT } from "../i18n";
import { fmtBare, fmtNative, fmtNativeBare, isAccountCoin } from "../format";
import type { CoinInfo } from "../api/types";
import { assessLockFunds, type LockFunds } from "../api/tauri";

// The funds gate shown on the make/take decision screens: when the core wallet
// can't cover the leg the user would LOCK (amount + funding fee), this red note
// explains the shortfall and the confirm button is disabled (the engine refuses
// it too — this just surfaces it before the click). Renders nothing when funds
// are sufficient or the check couldn't run.
export default function InsufficientFunds({ check }: { check: LockFunds | null }) {
  const { symOf } = useApp();
  const t = useT();
  if (!check || check.ok) return null;
  const sym = symOf(check.coin);
  return (
    <Alert severity="error" sx={{ py: 0.5, fontSize: 12.5 }}>
      {t("funds.insufficient", {
        sym,
        need: fmtBare(check.needSat, check.coin),
        have: fmtBare(check.haveSat, check.coin),
      })}
    </Alert>
  );
}

/** The account coin of a pair that cannot pay a swap's network fees right
 *  now, if any. Either side counts: locking, claiming and refunding a token
 *  are all paid in the chain's own coin (USDT on TRON: TRX), and the engine
 *  refuses to start a swap the account could not see through. */
export function gasShort(coins: CoinInfo[], ...pair: string[]): CoinInfo | undefined {
  return coins.find((c) => pair.includes(c.id) && c.kind === "account" && c.gas_ready === false);
}

/** What a swap with a token on a contract chain needs besides the token: the
 *  chain's own coin for the fees. A plain fact line while the account holds
 *  enough; the red note that also blocks the confirm when it does not. Renders
 *  nothing for a pair without such a coin. */
export function GasNotice({ pair }: { pair: string[] }) {
  const { coins, symOf } = useApp();
  const t = useT();
  const coin = coins.find((c) => pair.includes(c.id) && isAccountCoin(c.id));
  if (!coin) return null;
  const vars = {
    sym: symOf(coin.id),
    gas: coin.gas_symbol ?? "",
    // The balance as the wallet card writes it.
    have: coin.gas_balance != null ? fmtNativeBare(coin.gas_balance, coin.gas_decimals) : "?",
    need: fmtNative(coin.gas_reserve ?? 0, coin.gas_decimals),
  };
  return coin.gas_ready === false ? (
    <Alert severity="error" sx={{ py: 0.5, fontSize: 12.5 }}>
      {t("funds.gasShort", vars)}
    </Alert>
  ) : (
    <Typography sx={{ fontSize: 12, color: "text.secondary" }}>{t("funds.gasNote", vars)}</Typography>
  );
}

// The streaming variant of the funds gate, rendered INSIDE a confirm body so the
// review dialog opens instantly and the chain-touching check (balance + fee
// estimate) resolves in place, like FeePreview. While the check is pending — or
// when it can't be assessed — the confirm button stays ENABLED (the engine
// refuses authoritatively; this gate is the friendly warning, not the
// enforcement); it disables the button only when the check resolves not-ok.
export function LockFundsGate({
  lockCoin,
  otherCoin,
  amountSat,
}: {
  lockCoin: string;
  otherCoin: string;
  amountSat: number;
}) {
  const t = useT();
  const { coins } = useApp();
  const noGas = !!gasShort(coins, lockCoin, otherCoin);
  const setConfirmDisabled = useConfirmDisable();
  // undefined = still checking; null = couldn't be assessed (never blocks).
  const [funds, setFunds] = useState<LockFunds | null | undefined>(undefined);

  useEffect(() => {
    let alive = true;
    setFunds(undefined);
    setConfirmDisabled(noGas);
    void assessLockFunds(lockCoin, otherCoin, amountSat).then((f) => {
      if (!alive) return;
      setFunds(f);
      setConfirmDisabled((f ? !f.ok : false) || noGas);
    });
    return () => {
      alive = false;
    };
  }, [lockCoin, otherCoin, amountSat, noGas, setConfirmDisabled]);

  // A stable one-line slot either way: the "checking" line resolving to a
  // clean bill of health must not shrink the dialog (the funds twin of the
  // FeePreview reservation, #140).
  if (funds === undefined) {
    return (
      <Typography sx={{ fontSize: 12, color: "text.secondary", fontStyle: "italic", minHeight: 18 }}>
        {t("funds.checking")}
      </Typography>
    );
  }
  return (
    <Box sx={{ minHeight: 18 }}>
      <InsufficientFunds check={funds} />
    </Box>
  );
}
