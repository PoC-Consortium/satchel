import { useEffect, useState } from "react";
import { Alert, Box, Button, Typography } from "@mui/material";
import { ReceiveDialog } from "../dialogs/WalletActions";
import { useApp } from "../AppContext";
import { useConfirmDisable } from "../ui/ConfirmProvider";
import { useT } from "../i18n";
import { fmtBare } from "../format";
import { assessLockFunds, type LockFunds } from "../api/tauri";

// The funds gate shown on the make/take decision screens: when the core wallet
// can't cover the leg the user would LOCK (amount + funding fee), this red note
// explains the shortfall and the confirm button is disabled (the engine refuses
// it too — this just surfaces it before the click). Renders nothing when funds
// are sufficient or the check couldn't run.
export default function InsufficientFunds({ check }: { check: LockFunds | null }) {
  const { symOf, coins } = useApp();
  const t = useT();
  // pep-dex: say how much is missing and offer to receive it right here.
  const [receiving, setReceiving] = useState(false);
  if (!check || check.ok) return null;
  const sym = symOf(check.coin);
  const coin = coins.find((c) => c.id === check.coin);
  const missing = Math.max(0, check.needSat - check.haveSat);
  return (
    <Alert
      severity="error"
      sx={{ py: 0.5, fontSize: 12.5, alignItems: "center" }}
      action={
        coin ? (
          <Button color="inherit" size="small" variant="outlined" onClick={() => setReceiving(true)}>
            {t("wallets.receive")}
          </Button>
        ) : undefined
      }
    >
      <Typography sx={{ fontSize: 13, fontWeight: 600 }}>{t("simple.missing", { amt: fmtBare(missing), sym })}</Typography>
      <Typography sx={{ fontSize: 12 }}>
        {t("funds.insufficient", {
          sym,
          need: fmtBare(check.needSat),
          have: fmtBare(check.haveSat),
        })}
      </Typography>
      {receiving && coin && <ReceiveDialog coin={coin} onClose={() => setReceiving(false)} />}
    </Alert>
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
  const setConfirmDisabled = useConfirmDisable();
  // undefined = still checking; null = couldn't be assessed (never blocks).
  const [funds, setFunds] = useState<LockFunds | null | undefined>(undefined);

  useEffect(() => {
    let alive = true;
    setFunds(undefined);
    setConfirmDisabled(false);
    void assessLockFunds(lockCoin, otherCoin, amountSat).then((f) => {
      if (!alive) return;
      setFunds(f);
      setConfirmDisabled(f ? !f.ok : false);
    });
    return () => {
      alive = false;
    };
  }, [lockCoin, otherCoin, amountSat, setConfirmDisabled]);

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
