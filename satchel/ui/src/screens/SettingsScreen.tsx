import { useEffect, useState } from "react";
import {
  Box,
  Button,
  Card,
  CardContent,
  IconButton,
  MenuItem,
  Select,
  Switch,
  Tab,
  Tabs,
  TextField,
  ToggleButton,
  ToggleButtonGroup,
  Typography,
} from "@mui/material";
import { useColorScheme } from "@mui/material/styles";
import DarkModeOutlinedIcon from "@mui/icons-material/DarkModeOutlined";
import LightModeOutlinedIcon from "@mui/icons-material/LightModeOutlined";
import SettingsBrightnessOutlinedIcon from "@mui/icons-material/SettingsBrightnessOutlined";
import CloseIcon from "@mui/icons-material/Close";
import ArrowUpwardIcon from "@mui/icons-material/ArrowUpward";
import type { ReactNode } from "react";
import { useApp } from "../AppContext";
import { usePrefs } from "../prefs";
import { useI18n, useT, LANGUAGES } from "../i18n";
import { ensureNotifyPermission, sendTestNotification } from "../notify";
import type { NotifyPrefs, UiPrefs } from "../api/types";
import { useUpdate } from "../update";
import { C } from "../theme";
import { BRAND } from "../brand";
import { errMsg, listCoinConfig, rpc, saveBoard, saveNostrRelays } from "../api/tauri";
import CoinsScreen from "./CoinsScreen";

// UI-3: Settings is split into MUI Tabs — General/Appearance (theme, language),
// Coins (node config), Network (relays + boards), Notifications (issue #55),
// About (version + update check + the trust-model note). All prior
// functionality is preserved; it is only reorganised behind tabs.
type SettingsTab = "general" | "coins" | "network" | "fees" | "notifications" | "about";

export default function SettingsScreen({ initialTab }: { initialTab?: string }) {
  const t = useT();
  // Deep-link support: an empty-state CTA can open Settings straight on the
  // Coins tab (navigate("settings", "coins")). Falls back to General.
  const [tab, setTab] = useState<SettingsTab>((initialTab as SettingsTab) || "general");

  return (
    <Box sx={{ display: "flex", flexDirection: "column", gap: 2.5 }}>
      <Box>
        <Typography variant="h1" sx={{ fontSize: 18, mb: 0.5 }}>
          {t("settings.title")}
        </Typography>
        <Typography sx={{ color: "text.secondary", fontSize: 13 }}>
          {t("settings.subtitle")}
        </Typography>
      </Box>

      <Tabs
        value={tab}
        onChange={(_, v: SettingsTab) => setTab(v)}
        variant="scrollable"
        scrollButtons="auto"
        sx={{ borderBottom: 1, borderColor: "divider", minHeight: 40 }}
      >
        <Tab value="general" label={t("settings.tabGeneral")} sx={{ minHeight: 40 }} />
        <Tab value="coins" label={t("settings.tabCoins")} sx={{ minHeight: 40 }} />
        <Tab value="network" label={t("settings.tabNetwork")} sx={{ minHeight: 40 }} />
        <Tab value="fees" label={t("settings.tabFees")} sx={{ minHeight: 40 }} />
        <Tab value="notifications" label={t("notify.tab")} sx={{ minHeight: 40 }} />
        <Tab value="about" label={t("settings.tabAbout")} sx={{ minHeight: 40 }} />
      </Tabs>

      {tab === "general" && <GeneralTab />}
      {tab === "coins" && <CoinsTab />}
      {tab === "network" && <NetworkTab />}
      {tab === "fees" && <FeesTab />}
      {tab === "notifications" && <NotificationsTab />}
      {tab === "about" && <AboutTab />}
    </Box>
  );
}

function GeneralTab() {
  const t = useT();
  return (
    <Section title={t("settings.appearance")}>
      <Row label={t("settings.theme")} hint={t("settings.themeHint")}>
        <ThemeToggle />
      </Row>
      <Row label={t("settings.language")} hint={t("settings.languageHint")}>
        <LanguageSelect />
      </Row>
    </Section>
  );
}

function CoinsTab() {
  const t = useT();
  const { prefs, update } = usePrefs();
  return (
    <Box sx={{ display: "flex", flexDirection: "column", gap: 2.5 }}>
      <Section title={t("settings.coins")}>
        <Typography sx={{ color: "text.secondary", fontSize: 13, mb: 2 }}>
          {t("settings.coinsHint")}
        </Typography>
        {/* Coins moved out of the top-level nav: node setup is configuration. */}
        <CoinsScreen />
      </Section>
      {/* Expert options. Only when this brand leaves shipped coins out: the
          switch shows them all (persisted as UiPrefs.all_coins). The coin
          cards above, the pair list and the noticeboard follow at once. */}
      {BRAND.hidden_coins.length > 0 && (
        <Section title={t("settings.expert")}>
          <Row label={t("settings.allCoins")} hint={t("settings.allCoinsHint")}>
            <Switch
              checked={prefs.all_coins}
              onChange={(_, on) => update({ all_coins: on })}
              slotProps={{ input: { "aria-label": t("settings.allCoins") } }}
            />
          </Row>
        </Section>
      )}
    </Box>
  );
}

// Network transports — two independent, equal noticeboards (the engine fans a
// post out across both): the decentralized Nostr relay set (prewired) and any
// optional self-hosted Corkboards. Each is a plain add/remove URL list; saving
// relaunches the active merchant's pactd so it picks the transports up.
function NetworkTab() {
  const { log } = useApp();
  const t = useT();
  const [boards, setBoards] = useState<string[]>([]);
  const [relays, setRelays] = useState<string[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");

  async function load() {
    try {
      const cfg = await listCoinConfig();
      setBoards(cfg.board_urls || []);
      setRelays(cfg.nostr_relays || []);
    } catch {
      /* ok */
    } finally {
      setLoaded(true);
    }
  }
  useEffect(() => {
    void load();
  }, []);

  async function save() {
    setBusy(true);
    setStatus(t("settings.netSaving"));
    try {
      // Relays first so the default transport is live even if a board URL trips.
      await saveNostrRelays(relays.join(","));
      await saveBoard(boards.join(","));
      log(t("log.noticeboardUpdated"));
      setStatus(t("settings.netSaved"));
      await load();
    } catch (e) {
      setStatus(errMsg(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Section title={t("settings.network")}>
      {/* The network mode (mainnet/testnet/regtest) is fixed at launch (a CLI
          arg), not a setting — it's shown in the top-bar badge, so no row here. */}
      <UrlList
        title={t("settings.nostrRelays")}
        desc={t("settings.nostrRelaysDesc")}
        urls={relays}
        onChange={setRelays}
        placeholder="wss://relay.example.com"
        emptyLabel={t("settings.nostrRelaysOff")}
        validate={(u) => /^wss?:\/\/.+/i.test(u)}
        invalidLabel={t("settings.relayInvalid")}
        disabled={busy}
      />
      <UrlList
        title={t("settings.boards")}
        desc={t("settings.boardsDesc")}
        urls={boards}
        onChange={setBoards}
        placeholder="http://host:port"
        emptyLabel={t("settings.boardsNone")}
        validate={(u) => /^https?:\/\/.+/i.test(u)}
        invalidLabel={t("settings.boardInvalid")}
        disabled={busy}
      />

      <Box sx={{ display: "flex", alignItems: "center", gap: 1.5, mt: 1.5 }}>
        <Button variant="contained" onClick={() => void save()} disabled={busy || !loaded}>
          {t("settings.netSave")}
        </Button>
        {status && (
          <Typography sx={{ fontSize: 13, color: "text.secondary" }}>{status}</Typography>
        )}
      </Box>
    </Section>
  );
}

// A plain editable list of URLs (one transport kind). Rows have a remove button;
// the input validates the scheme before adding and de-dupes silently.
function UrlList({
  title,
  desc,
  urls,
  onChange,
  placeholder,
  emptyLabel,
  validate,
  invalidLabel,
  disabled,
}: {
  title: string;
  desc: string;
  urls: string[];
  onChange: (next: string[]) => void;
  placeholder: string;
  emptyLabel: string;
  validate: (u: string) => boolean;
  invalidLabel: string;
  disabled?: boolean;
}) {
  const t = useT();
  const [draft, setDraft] = useState("");
  const [err, setErr] = useState("");

  function add() {
    const u = draft.trim();
    if (!u) return;
    if (!validate(u)) {
      setErr(invalidLabel);
      return;
    }
    if (!urls.includes(u)) onChange([...urls, u]);
    setDraft("");
    setErr("");
  }

  return (
    <Box sx={{ py: 1.5, borderTop: 1, borderColor: "divider" }}>
      <Typography sx={{ fontWeight: 600, fontSize: 14 }}>{title}</Typography>
      <Typography sx={{ color: "text.secondary", fontSize: 12, mb: 1.25 }}>{desc}</Typography>

      {urls.length === 0 ? (
        <Typography sx={{ fontSize: 13, color: "text.secondary", fontStyle: "italic", mb: 1.25 }}>
          {emptyLabel}
        </Typography>
      ) : (
        <Box sx={{ display: "flex", flexDirection: "column", gap: 0.5, mb: 1.25 }}>
          {urls.map((u) => (
            <Box
              key={u}
              sx={{
                display: "flex",
                alignItems: "center",
                gap: 1,
                bgcolor: "action.hover",
                borderRadius: 1,
                pl: 1.25,
                pr: 0.5,
                py: 0.25,
              }}
            >
              <Typography
                sx={{
                  flex: 1,
                  minWidth: 0,
                  fontSize: 13,
                  fontFamily: "monospace",
                  overflow: "hidden",
                  textOverflow: "ellipsis",
                  whiteSpace: "nowrap",
                }}
              >
                {u}
              </Typography>
              <IconButton
                size="small"
                disabled={disabled}
                aria-label={t("settings.removeUrl")}
                onClick={() => onChange(urls.filter((x) => x !== u))}
              >
                <CloseIcon fontSize="small" />
              </IconButton>
            </Box>
          ))}
        </Box>
      )}

      <Box sx={{ display: "flex", gap: 1, alignItems: "flex-start" }}>
        <TextField
          size="small"
          fullWidth
          placeholder={placeholder}
          value={draft}
          disabled={disabled}
          error={!!err}
          helperText={err || undefined}
          onChange={(e) => {
            setDraft(e.target.value);
            setErr("");
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              add();
            }
          }}
        />
        <Button
          size="small"
          variant="outlined"
          color="inherit"
          disabled={disabled}
          onClick={add}
          sx={{ flex: "none", mt: 0.25 }}
        >
          {t("settings.addUrl")}
        </Button>
      </Box>
    </Box>
  );
}

// Fee-bump policy — per the active merchant (pactd's store owns it; the engine
// reloads it on launch). Read via getfeepolicy, written via setfeepolicy (typed,
// applied live, no relaunch). Two knobs, both funding-side; every fee is
// market-derived, so there is no minimum-fee floor to expose. (The v2 redeem
// over-provision knob was removed — redeems commit at market and the CPFP nurse
// lifts them if fees climb.)
type FeePolicy = {
  max_feerate_sat_vb: number;
  reservation_mult: number;
};

const FEE_DEFAULTS: FeePolicy = {
  max_feerate_sat_vb: 500,
  reservation_mult: 3,
};

function FeesTab() {
  const t = useT();
  const { log } = useApp();
  const [pol, setPol] = useState<FeePolicy>(FEE_DEFAULTS);
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");

  async function load() {
    try {
      const p = await rpc<FeePolicy>("getfeepolicy", []);
      setPol({ ...FEE_DEFAULTS, ...p });
    } catch {
      /* keep defaults if the engine isn't ready */
    } finally {
      setLoaded(true);
    }
  }
  useEffect(() => {
    void load();
  }, []);

  async function save() {
    setBusy(true);
    setStatus(t("settings.feeSaving"));
    try {
      // Positional params: max, reservation.
      await rpc("setfeepolicy", [pol.max_feerate_sat_vb, pol.reservation_mult]);
      log(t("log.feePolicyUpdated"));
      setStatus(t("settings.feeSaved"));
      await load();
    } catch (e) {
      setStatus(errMsg(e));
    } finally {
      setBusy(false);
    }
  }

  const num = (key: keyof FeePolicy, min: number, max: number) => (
    <TextField
      size="small"
      type="number"
      value={pol[key]}
      disabled={busy}
      slotProps={{ htmlInput: { min, max, step: 1 } }}
      onChange={(e) => {
        const v = Math.floor(Number(e.target.value));
        if (Number.isFinite(v)) setPol({ ...pol, [key]: v });
      }}
      sx={{ width: 120 }}
    />
  );

  // Built outside the JSX so the field-key string literals aren't flagged by the
  // i18n no-literal-string guard (they are property keys, not display copy).
  const maxField = num("max_feerate_sat_vb", 1, 500);
  const reservationField = num("reservation_mult", 1, 100);

  return (
    <Section title={t("settings.fees")}>
      <Typography sx={{ color: "text.secondary", fontSize: 13, mb: 0.5 }}>
        {t("settings.feesScope")}
      </Typography>
      <Typography sx={{ color: "text.secondary", fontSize: 13, mb: 1.5 }}>
        {t("settings.feesIntro")}
      </Typography>
      <Row label={t("settings.feeMax")} hint={t("settings.feeMaxHint")}>
        {maxField}
      </Row>
      <Row label={t("settings.feeReservation")} hint={t("settings.feeReservationHint")}>
        {reservationField}
      </Row>
      <Box sx={{ display: "flex", alignItems: "center", gap: 1.5, mt: 1.5 }}>
        <Button variant="contained" onClick={() => void save()} disabled={busy || !loaded}>
          {t("settings.feeSave")}
        </Button>
        <Button
          variant="outlined"
          color="inherit"
          disabled={busy}
          onClick={() => setPol(FEE_DEFAULTS)}
        >
          {t("settings.feeReset")}
        </Button>
        {status && <Typography sx={{ fontSize: 13, color: "text.secondary" }}>{status}</Typography>}
      </Box>
    </Section>
  );
}

// Desktop notifications (issue #55): one master switch + a per-event sub-toggle
// each. Persisted in satchel.json via UiPrefs.notify (mechanism a — a pure
// UI/OS concern, never engine config). The actual firing lives in notify.ts,
// driven by the global swaps poll.
function NotificationsTab() {
  const t = useT();
  const { prefs, update } = usePrefs();
  const n = prefs.notify;
  const [status, setStatus] = useState("");

  function set(patch: Partial<NotifyPrefs>) {
    update({ notify: { ...n, ...patch } });
    // Turning the master switch on is the natural moment to ask the OS for
    // permission (before the first swap event needs it).
    if (patch.enabled) {
      void ensureNotifyPermission().then((ok) => setStatus(ok ? "" : t("notify.denied")));
    }
  }

  const toggle = (key: keyof NotifyPrefs, label: string, hint: string) => (
    <Row key={key} label={label} hint={hint}>
      <Switch
        checked={n[key]}
        disabled={key !== "enabled" && !n.enabled}
        onChange={(_, on) => set({ [key]: on })}
        slotProps={{ input: { "aria-label": label } }}
      />
    </Row>
  );

  async function test() {
    // "Sent" is only "handed to the OS" — Windows may still swallow it for
    // unpackaged dev builds (no AppUserModelID), so say so instead of
    // pretending silence is success.
    setStatus((await sendTestNotification()) ? t("notify.testSent") : t("notify.denied"));
  }

  // Built outside the JSX so the pref-key string literals aren't flagged by the
  // i18n no-literal-string guard (they are property keys, not display copy) —
  // the same trick FeesTab uses for its field keys.
  const rows = (
    [
      ["enabled", "master", "masterHint"],
      ["swap_started", "evStarted", "evStartedHint"],
      ["locks", "evLocks", "evLocksHint"],
      ["completed", "evCompleted", "evCompletedHint"],
      ["failed", "evFailed", "evFailedHint"],
      ["reorg", "evReorg", "evReorgHint"],
    ] as Array<[keyof NotifyPrefs, string, string]>
  ).map(([key, label, hint]) => toggle(key, t(`notify.${label}`), t(`notify.${hint}`)));

  return (
    <Section title={t("notify.section")}>
      <Typography sx={{ color: "text.secondary", fontSize: 13, mb: 1.5 }}>
        {t("notify.intro")}
      </Typography>
      {rows}
      <Box sx={{ display: "flex", alignItems: "center", gap: 1.5, mt: 1.5 }}>
        <Button variant="outlined" color="inherit" disabled={!n.enabled} onClick={() => void test()}>
          {t("notify.test")}
        </Button>
        {status && (
          <Typography sx={{ fontSize: 13, color: "warning.main" }}>{status}</Typography>
        )}
      </Box>
    </Section>
  );
}

function AboutTab() {
  const t = useT();
  const { info } = useApp();
  // The live version + update state come from the same UpdateProvider the sidebar
  // badge uses (issue #121) — so "Check for updates" here opens the very dialog
  // the version-click in the left menu does, and the indicator matches. The
  // version string is the backend's (rc-tagged), not the static build constant.
  const { version, info: update, showBadge, openDialog } = useUpdate();
  // The wire epochs this build speaks (rc10), straight from getinfo — offer
  // chips on the Corkboard show the same numbers, so a user can see at a
  // glance whether an offer matches their build.
  const wires = info?.wire_epochs ?? {};
  const protoLine = [
    `${t("makeOffer.protoStandard")} v${wires["pact-htlc-v1"] ?? 1}`,
    `${t("coins.protoPrivate")} v${wires["pact-htlc-v2"] ?? 1}`,
  ].join(" · ");
  return (
    <Section title={t("settings.about")}>
      {/* Version + update check (issue #121, phoenix About-parity): shows the
          installed version, an up-arrow + latest version when a newer release
          exists, and a button that re-checks and opens the shared UpdateDialog
          (release notes + link) — the same one the sidebar version badge opens. */}
      <Row label={t("settings.version", { version })}>
        <Box sx={{ display: "flex", alignItems: "center", gap: 1.5 }}>
          {showBadge ? (
            <Box sx={{ display: "flex", alignItems: "center", gap: 0.5 }}>
              <ArrowUpwardIcon sx={{ fontSize: 15, color: "primary.main" }} />
              <Typography sx={{ fontSize: 13, color: "primary.main" }}>{t("update.title")}</Typography>
              <Typography sx={{ fontSize: 13, fontFamily: C.mono, color: "primary.main", fontWeight: 600 }}>
                v{update?.latestVersion}
              </Typography>
            </Box>
          ) : (
            <Typography sx={{ fontSize: 13, color: "text.secondary" }}>
              {t("settings.updateUpToDate")}
            </Typography>
          )}
          <Button
            size="small"
            variant={showBadge ? "contained" : "outlined"}
            color={showBadge ? "primary" : "inherit"}
            onClick={openDialog}
            sx={{ flex: "none" }}
          >
            {t("settings.checkUpdate")}
          </Button>
        </Box>
      </Row>
      <Row label={t("settings.protocols")} hint={t("settings.protocolsHint")}>
        <Typography sx={{ fontSize: 13, color: "text.secondary", fontFamily: C.mono }}>
          {protoLine}
        </Typography>
      </Row>
      {/* Multi-machine id (#122): the short label of this install. If the same
          seed runs on another machine, swaps it drives appear as "Another
          machine" in the dock, tagged with ITS label — this is how you tell
          your machines apart and know which to take over. */}
      {info?.machine_label && (
        <Row label={t("settings.machine")} hint={t("settings.machineHint")}>
          <Typography sx={{ fontSize: 13, color: "text.secondary", fontFamily: C.mono }}>
            {info.machine_label}
          </Typography>
        </Row>
      )}
      <Box sx={{ mt: 1 }}>
        <Typography sx={{ fontWeight: 600, fontSize: 13, mb: 0.5 }}>
          {t("settings.trustModel")}
        </Typography>
        <Typography sx={{ color: "text.secondary", fontSize: 13 }}>
          {t("settings.trustModelBody")}
        </Typography>
      </Box>
      <Box sx={{ mt: 1.5 }}>
        <Typography sx={{ fontWeight: 600, fontSize: 13, mb: 0.5, color: "warning.main" }}>
          {t("disclaimer.title")}
        </Typography>
        <Typography sx={{ color: "text.secondary", fontSize: 13 }}>
          {t("disclaimer.body")}
        </Typography>
      </Box>
    </Section>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Card variant="outlined">
      <CardContent>
        <Typography
          sx={{ fontSize: 12, textTransform: "uppercase", letterSpacing: "0.08em", color: "text.secondary", mb: 1.5 }}
        >
          {title}
        </Typography>
        {children}
      </CardContent>
    </Card>
  );
}

function Row({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <Box
      sx={{
        display: "flex",
        alignItems: "center",
        gap: 2,
        py: 1.25,
        "&:not(:last-of-type)": { borderBottom: 1, borderColor: "divider" },
      }}
    >
      <Box sx={{ flex: 1, minWidth: 0 }}>
        <Typography sx={{ fontWeight: 600, fontSize: 14 }}>{label}</Typography>
        {hint && <Typography sx={{ color: "text.secondary", fontSize: 12 }}>{hint}</Typography>}
      </Box>
      <Box sx={{ flex: "none" }}>{children}</Box>
    </Box>
  );
}

function ThemeToggle() {
  const { mode, setMode } = useColorScheme();
  const { prefs, update } = usePrefs();
  const t = useT();
  // SSR/first paint guard — `mode` is undefined until mounted on the client;
  // fall back to the persisted pref so the toggle shows the saved choice.
  const value = mode ?? prefs.theme;
  return (
    <ToggleButtonGroup
      exclusive
      size="small"
      value={value}
      onChange={(_, v) => {
        if (!v) return;
        setMode(v); // repaint now
        update({ theme: v as UiPrefs["theme"] }); // persist to satchel.json
      }}
      aria-label={t("settings.theme")}
    >
      <ToggleButton value="light" aria-label={t("settings.themeLight")}>
        <LightModeOutlinedIcon fontSize="small" sx={{ mr: 0.75 }} />
        {t("settings.themeLight")}
      </ToggleButton>
      <ToggleButton value="dark" aria-label={t("settings.themeDark")}>
        <DarkModeOutlinedIcon fontSize="small" sx={{ mr: 0.75 }} />
        {t("settings.themeDark")}
      </ToggleButton>
      <ToggleButton value="system" aria-label={t("settings.themeSystem")}>
        <SettingsBrightnessOutlinedIcon fontSize="small" sx={{ mr: 0.75 }} />
        {t("settings.themeSystem")}
      </ToggleButton>
    </ToggleButtonGroup>
  );
}

function LanguageSelect() {
  const { lang, setLang } = useI18n();
  return (
    <Select size="small" value={lang} onChange={(e) => setLang(e.target.value)} sx={{ minWidth: 160 }}>
      {LANGUAGES.map((l) => (
        <MenuItem key={l.code} value={l.code}>
          {l.nativeName}
        </MenuItem>
      ))}
    </Select>
  );
}
