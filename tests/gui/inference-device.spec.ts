import { test, expect, type Page } from "@playwright/test";
import path from "path";
import { installTauriMock, mockInvokeResponse } from "./tauri-mock";

const indexPath = "file://" + path.resolve(__dirname, "../../frontend/index.html");

// 新カタログ（旧 esrgan-4x を含まない）。device 表示名の解決に使う。
const ENTRIES = [
  { id: "none", display_name: "None", scale: 1, downloadable: false, present: true },
  { id: "lanczos", display_name: "Lanczos", scale: 4, downloadable: false, present: true },
  { id: "nearest", display_name: "Nearest", scale: 4, downloadable: false, present: true },
  { id: "r-esrgan-general-4xv3", display_name: "R-ESRGAN General 4xV3", scale: 4, downloadable: true, present: true },
  { id: "r-esrgan-animevideo", display_name: "R-ESRGAN AnimeVideo", scale: 4, downloadable: true, present: false },
  { id: "r-esrgan-4x-plus", display_name: "R-ESRGAN 4x+", scale: 4, downloadable: true, present: false },
  { id: "r-esrgan-4x-plus-anime6b", display_name: "R-ESRGAN 4x+ Anime6B", scale: 4, downloadable: true, present: false },
  { id: "r-esrgan-2x-plus", display_name: "R-ESRGAN 2x+", scale: 2, downloadable: true, present: false },
  { id: "swinir-4x", display_name: "SwinIR 4x", scale: 4, downloadable: true, present: false },
].map((e) => ({ ...e, check_error: null, converter_available: false }));

const LISTING = {
  entries: ENTRIES,
  selection_order: ENTRIES.map((e) => e.id),
  model_dir_present: true,
};

const GPU = { backend: "gpu_directml", label: "GPU (DirectML)", fallback_reasons: [] };
const CPU = { backend: "cpu", label: "CPU", fallback_reasons: ["DirectML 初期化失敗: x", "二つ目の理由"] };

/** listen のハンドラを捕捉し、テストからイベントを発火できるようにする。 */
async function installListenCapture(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const handlers: Record<string, ((ev: unknown) => void)[]> = {};
    (window as any).__handlers__ = handlers;
    (window as any).__TAURI__.event.listen = async (name: string, handler: (ev: unknown) => void) => {
      (handlers[name] ||= []).push(handler);
      return () => {
        handlers[name] = (handlers[name] || []).filter((h) => h !== handler);
      };
    };
  });
}

async function emit(page: Page, name: string, payload: unknown): Promise<void> {
  await page.evaluate(
    ({ name, payload }) => {
      for (const h of (window as any).__handlers__[name] || []) h({ payload });
    },
    { name, payload }
  );
}

/** フォルダ読込とモデル取得を済ませ、推論を実行して完了購読を張る。 */
async function startInference(page: Page): Promise<void> {
  await mockInvokeResponse(page, "list_images", {
    items: [{ path: "C:\\mock\\dir\\a.png", file_name: "a.png", has_tag_file: false }],
    truncated: false,
    total: 1,
  });
  await mockInvokeResponse(page, "list_catalog", {
    variants: [{ variant: { id: "m1", display_name: "M1" }, present: true }],
    excluded: [],
    model_dir_present: true,
  });
  await page.evaluate(() => {
    (window as any).__TAURI__.dialog.open = async () => "C:\\mock\\dir";
  });
  await page.locator("#select-folder").click();
  await expect(page.locator("#thumb-grid .thumb")).toHaveCount(1);
  await page.locator('.ops-tab[data-tab="model"]').click();
  await page.locator("#model-refresh").click();
  await expect(page.locator("#infer-model option")).toHaveCount(1);
  await page.locator('.ops-tab[data-tab="infer"]').click();
  await page.locator("#infer-run").click();
  await expect.poll(async () => page.evaluate(() => ((window as any).__handlers__["inference://complete"] || []).length)).toBe(1);
}

const OVERVIEW = { adopted: [], discarded: [] };

test.describe("推論デバイスの表示", () => {
  test.beforeEach(async ({ page }) => {
    await installTauriMock(page);
    await installListenCapture(page);
    await page.goto(indexPath);
  });

  test("バッチ推論完了: GPU を表示し、fallback_reasons が無ければ title を付けない", async ({ page }) => {
    await startInference(page);
    await emit(page, "inference://complete", { overview: OVERVIEW, device: GPU });
    const el = page.locator("#overview-result");
    await expect(el).toContainText("推論: GPU (DirectML)");
    await expect(el).not.toHaveAttribute("title", /.+/);
  });

  test("バッチ推論完了: CPU を表示し、fallback_reasons を改行区切りで title に入れる", async ({ page }) => {
    await startInference(page);
    await emit(page, "inference://complete", { overview: OVERVIEW, device: CPU });
    const el = page.locator("#overview-result");
    await expect(el).toContainText("推論: CPU");
    await expect(el).toHaveAttribute("title", "DirectML 初期化失敗: x\n二つ目の理由");
  });

  test("バッチ推論完了: device が無い応答では推論表示も title も出さない", async ({ page }) => {
    await startInference(page);
    await emit(page, "inference://complete", { overview: OVERVIEW, device: CPU });
    await emit(page, "inference://complete", { overview: OVERVIEW });
    const el = page.locator("#overview-result");
    await expect(el).toContainText("一覧を更新");
    await expect(el).not.toContainText("推論:");
    await expect(el).not.toHaveAttribute("title", /.+/);
  });
});

test.describe("アップスケールのデバイス表示", () => {
  test.beforeEach(async ({ page }) => {
    await installTauriMock(page);
    await installListenCapture(page);
    await page.goto(indexPath);
    await mockInvokeResponse(page, "list_upscalers", LISTING);
    await page.locator('.ops-tab[data-tab="upscale"]').click();
    await expect(page.locator("#upscale-main-select")).toHaveValue("none");
    await page.locator("#upscale-source-input").check();
    await page.locator("#upscale-input-folder").fill("C:\\mock\\in");
    await page.locator("#upscale-output-folder").fill("C:\\mock\\out");
    await page.locator("#upscale-run").click();
    await expect
      .poll(async () => page.evaluate(() => ((window as any).__handlers__["upscale://complete"] || []).length))
      .toBe(1);
  });

  const REPORT = { total: 2, excluded: 0, succeeded: 2, conflicted: 0, failed: 0, cancelled: 0, messages: [] };

  test("report.devices を表示名付きで 1 行ずつ表示し、fallback_reasons を title に入れる", async ({ page }) => {
    await emit(page, "upscale://complete", {
      ...REPORT,
      devices: [
        { upscaler: "r-esrgan-4x-plus", device: GPU },
        { upscaler: "swinir-4x", device: CPU },
        { upscaler: "unknown-id", device: GPU },
      ],
    });
    const rows = page.locator("#upscale-report .report-device");
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(0)).toHaveText("R-ESRGAN 4x+: GPU (DirectML)");
    await expect(rows.nth(0)).not.toHaveAttribute("title", /.+/);
    await expect(rows.nth(1)).toHaveText("SwinIR 4x: CPU");
    await expect(rows.nth(1)).toHaveAttribute("title", "DirectML 初期化失敗: x\n二つ目の理由");
    // 一覧に無い id は id をそのまま使う。
    await expect(rows.nth(2)).toHaveText("unknown-id: GPU (DirectML)");
  });

  test("devices が無い/空の応答ではデバイス表示を出さない", async ({ page }) => {
    await emit(page, "upscale://complete", REPORT);
    await expect(page.locator("#upscale-report .report-counts")).toBeVisible();
    await expect(page.locator("#upscale-report .report-devices")).toHaveCount(0);
  });
});

test.describe("保存済み選択の旧 id", () => {
  test("localStorage に esrgan-4x が残っていても既定値にフォールバックする", async ({ page }) => {
    await installTauriMock(page);
    await page.addInitScript(() => {
      localStorage.setItem(
        "tageditor.upscale.lastSettings",
        JSON.stringify({ mainUpscaler: "esrgan-4x", secondaryUpscaler: "esrgan-4x" })
      );
    });
    await page.goto(indexPath);
    await mockInvokeResponse(page, "list_upscalers", LISTING);
    await page.locator('.ops-tab[data-tab="upscale"]').click();
    // 最初の Present（none）へフォールバックし、Secondary は「（なし）」になる。
    await expect(page.locator("#upscale-main-select")).toHaveValue("none");
    await expect(page.locator("#upscale-secondary-select")).toHaveValue("");
  });
});
