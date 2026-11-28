"use client";
import { useState } from "react";
import { useRouter } from "next/navigation";
import {
  Btn,
  Divider,
  Field,
  Input,
  Select,
  StainedPanel,
} from "./ornaments";
import { LaunchModal, type RegisterResult } from "./launch-modal";
import { useT, useLocale } from "./i18n-context";

const CHAIN_IDS: Record<string, number> = {
  Ethereum: 1,
  Optimism: 10,
  Base: 8453,
  Arbitrum: 42161,
  Gnosis: 100,
  Polygon: 137,
};

type RegisterMode = "contract" | "native" | "kaspa";

export const Register = () => {
  const router = useRouter();
  const locale = useLocale();
  const t = useT();
  const [mode, setMode] = useState<RegisterMode>("contract");
  const [address, setAddress] = useState("");
  const [chain, setChain] = useState("Ethereum");
  const [customChainId, setCustomChainId] = useState("");
  const [rpcUrl, setRpcUrl] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<RegisterResult | null>(null);
  // Kaspa: the argentc artifact.json (the covenant "ABI") uploaded by the user.
  const [artifact, setArtifact] = useState<{ app: string; id: string } | null>(null);
  const [artifactText, setArtifactText] = useState("");

  const loadArtifact = async (file: File | undefined) => {
    setArtifact(null);
    setError(null);
    if (!file) return;
    try {
      const text = await file.text();
      const parsed = JSON.parse(text);
      if (parsed?.generator?.name !== "argentc" || typeof parsed?.app !== "string") {
        throw new Error("not an argentc artifact.json");
      }
      setArtifactText(text);
      setArtifact({ app: parsed.app, id: String(parsed.id ?? "") });
    } catch (err) {
      setError(`${t("register.kaspaArtifactInvalid")}: ${String(err)}`);
    }
  };

  const isCustomChain = !(chain in CHAIN_IDS);
  const resolvedChainId = isCustomChain
    ? parseInt(customChainId, 10)
    : (CHAIN_IDS[chain] ?? 1);
  const validCustomChainId = !isCustomChain || (/^\d+$/.test(customChainId.trim()) && parseInt(customChainId, 10) > 0);
  const validAddress = /^0x[a-fA-F0-9]{40}$/.test(address);
  const canSubmit =
    !submitting &&
    (mode === "kaspa" ? artifact !== null : validCustomChainId && (mode === "native" || validAddress));

  const submit = async () => {
    setSubmitting(true);
    setError(null);
    try {
      const isNative = mode === "native";
      const res =
        mode === "kaspa"
          ? await fetch("/api/register-kaspa-app", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: `{"network":"testnet-10","artifact":${artifactText}}`,
            })
          : await fetch(isNative ? "/api/register-native" : "/api/register", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify(
                isNative
                  ? { chainId: resolvedChainId, rpcUrl: rpcUrl || undefined }
                  : { address, chainId: resolvedChainId, rpcUrl: rpcUrl || undefined }
              ),
            });
      const data = await res.json();
      if (res.ok) {
        setResult(data as RegisterResult);
      } else {
        setError(String((data as { error?: string }).error ?? "Registration failed"));
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <>
      <main className="page-pad" style={{ padding: "40px 32px 80px" }}>
        <div style={{ maxWidth: 900, margin: "0 auto" }}>
          {/* Header */}
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "flex-end",
              flexWrap: "wrap",
              gap: 16,
              marginBottom: 24,
            }}
          >
            <div>
              <h1
                className="display"
                style={{
                  fontSize: "clamp(36px, 5vw, 56px)",
                  margin: 0,
                  lineHeight: 1,
                }}
              >
                {t("register.title")}
              </h1>
              <p
                className="poetic"
                style={{
                  fontSize: 20,
                  color: "var(--ink-soft)",
                  marginTop: 8,
                  marginBottom: 0,
                }}
              >
                {t("register.subtitle")}
              </p>
            </div>
            <Btn kind="ghost" onClick={() => router.push(`/${locale}/explore`)}>
              {t("register.backToRegistry")}
            </Btn>
          </div>

          <Divider />

          <div
            className="register-grid"
            style={{
              display: "grid",
              gridTemplateColumns: "1.4fr 1fr",
              gap: 32,
              marginTop: 28,
              alignItems: "flex-start",
            }}
          >
            {/* Form panel */}
            <div
              className="register-form-panel"
              style={{
                padding: 32,
                background: "rgba(241,233,212,0.5)",
                border: "1px solid var(--line)",
              }}
            >
              <div style={{ display: "grid", gap: 20 }}>
                <Field label={t("register.typeLabel")}>
                  <Select
                    value={
                      mode === "contract"
                        ? t("register.typeContract")
                        : mode === "native"
                          ? t("register.typeNative")
                          : t("register.typeKaspa")
                    }
                    onChange={(v) =>
                      setMode(
                        v === t("register.typeNative")
                          ? "native"
                          : v === t("register.typeKaspa")
                            ? "kaspa"
                            : "contract"
                      )
                    }
                    options={[t("register.typeContract"), t("register.typeNative"), t("register.typeKaspa")]}
                  />
                </Field>

                {mode === "contract" && (
                  <div
                    className="register-form-row"
                    style={{
                      display: "grid",
                      gridTemplateColumns: "1fr 180px",
                      gap: 12,
                    }}
                  >
                    <Field label={t("register.contractAddress")}>
                      <Input
                        value={address}
                        onChange={(e) => setAddress(e.target.value)}
                        placeholder="0x…"
                        style={{ fontFamily: "var(--font-mono)" }}
                      />
                    </Field>
                    <Field label={t("register.chain")}>
                      <Select
                        value={chain}
                        onChange={setChain}
                        options={[...Object.keys(CHAIN_IDS), t("register.chainCustom")]}
                      />
                    </Field>
                  </div>
                )}

                {mode === "native" && (
                  <Field label={t("register.chain")}>
                    <Select
                      value={chain}
                      onChange={setChain}
                      options={[...Object.keys(CHAIN_IDS), t("register.chainCustom")]}
                    />
                  </Field>
                )}

                {mode === "kaspa" && (
                  <Field label={t("register.kaspaArtifact")} hint={t("register.kaspaArtifactHint")}>
                    <input
                      type="file"
                      accept=".json,application/json"
                      aria-label={t("register.kaspaArtifact")}
                      onChange={(e) => loadArtifact(e.target.files?.[0])}
                      style={{ fontFamily: "var(--font-mono)", fontSize: 13 }}
                    />
                  </Field>
                )}

                {mode !== "kaspa" && isCustomChain && (
                  <Field
                    label={t("register.chainIdLabel")}
                    hint={t("register.chainIdHint")}
                  >
                    <Input
                      value={customChainId}
                      onChange={(e) => setCustomChainId(e.target.value.replace(/\D/g, ""))}
                      placeholder="e.g. 42161"
                      style={{ fontFamily: "var(--font-mono)" }}
                    />
                  </Field>
                )}

                {mode !== "kaspa" && (
                  <Field
                    label={t("register.rpcUrl")}
                    hint={t("register.rpcHint")}
                  >
                    <Input
                      value={rpcUrl}
                      onChange={(e) => setRpcUrl(e.target.value)}
                      placeholder="https://…"
                      style={{ fontFamily: "var(--font-mono)" }}
                    />
                  </Field>
                )}
              </div>

              {/* Error */}
              {error && (
                <div
                  style={{
                    marginTop: 20,
                    padding: "12px 14px",
                    background: "rgba(139,37,50,0.08)",
                    border: "1px solid var(--wine)",
                    borderLeft: "3px solid var(--wine)",
                    fontSize: 13,
                    color: "var(--wine)",
                  }}
                >
                  {error}
                </div>
              )}

              {/* Submit */}
              <div
                style={{
                  marginTop: 28,
                  paddingTop: 24,
                  borderTop: "1px dashed var(--line)",
                  display: "flex",
                  justifyContent: "flex-end",
                }}
              >
                <Btn
                  kind="brass"
                  size="lg"
                  disabled={!canSubmit}
                  onClick={submit}
                >
                  {submitting ? t("register.submitting") : t("register.submit")}
                </Btn>
              </div>
            </div>

            {/* Side panel */}
            <div className="register-side" style={{ position: "sticky", top: 24 }}>
              <div
                style={{
                  border: "1px solid var(--line)",
                  background: "rgba(241,233,212,0.4)",
                  overflow: "hidden",
                }}
              >
                <div
                  style={{
                    height: 64,
                    background: "var(--ink)",
                    position: "relative",
                    overflow: "hidden",
                  }}
                >
                  <div style={{ position: "absolute", inset: 0, opacity: 0.3 }}>
                    <StainedPanel
                      seed={address.length || 1}
                      width={400}
                      height={64}
                    />
                  </div>
                </div>
                <div style={{ padding: 20 }}>
                  <div
                    className="smallcaps"
                    style={{
                      fontSize: 11,
                      color: "var(--ink-soft)",
                      marginBottom: 12,
                    }}
                  >
                    {t("register.checksLabel")}
                  </div>
                  {(mode === "kaspa"
                    ? [
                        [artifact ? `${t("register.checkArtifact")}: ${artifact.app}` : t("register.checkArtifact"), artifact !== null],
                        [t("register.checkChain") + " · Kaspa testnet-10", true],
                      ]
                    : mode === "contract"
                    ? [
                        [t("register.checkAddress"), validAddress],
                        [t("register.checkChain"), true],
                        ...(isCustomChain ? [[t("register.checkChainId"), validCustomChainId]] : []),
                        [t("register.checkCustomRpc"), rpcUrl.startsWith("http")],
                      ]
                    : [
                        [t("register.checkChain"), true],
                        ...(isCustomChain ? [[t("register.checkChainId"), validCustomChainId]] : []),
                        [t("register.checkCustomRpc"), rpcUrl.startsWith("http")],
                      ]
                  ).map(([label, ok]) => (
                    <div
                      key={String(label)}
                      style={{
                        display: "flex",
                        justifyContent: "space-between",
                        fontSize: 13,
                        padding: "5px 0",
                        color: ok
                          ? "var(--verdigris-deep)"
                          : "var(--ink-soft)",
                      }}
                    >
                      <span>
                        {ok ? "✓" : "○"} {label}
                      </span>
                    </div>
                  ))}
                </div>
              </div>

              <div
                style={{
                  marginTop: 16,
                  padding: "16px 18px",
                  background: "rgba(241,233,212,0.4)",
                  border: "1px solid var(--line)",
                  fontSize: 13,
                  color: "var(--ink-soft)",
                  lineHeight: 1.6,
                }}
              >
                <span
                  className="smallcaps"
                  style={{
                    fontSize: 10,
                    color: "var(--brass-deep)",
                    display: "block",
                    marginBottom: 6,
                  }}
                >
                  {t("register.howItWorks")}
                </span>
                {mode === "kaspa"
                  ? t("register.howItWorksKaspaDesc")
                  : mode === "native"
                    ? t("register.howItWorksNativeDesc")
                    : t("register.howItWorksDesc")}
              </div>
            </div>
          </div>
        </div>
      </main>

      {result && (
        <LaunchModal result={result} onCloseAction={() => setResult(null)} />
      )}
    </>
  );
};
