import { test, expect, type Page } from "@playwright/test";
import path from "path";
import { installTauriMock, mockInvokeResponse } from "./tauri-mock";

const indexPath = "file://" + path.resolve(__dirname, "../../frontend/index.html");

// 固定カタログ（定義順）。design.md のカタログ表に対応。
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

/** listen のハンドラを捕捉し、テストからイベントを発火できるようにする。 */
async function installListenCapture(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const handlers: Record<string, ((ev: unknown) => void)[]> = {};
    (window as any).__handlers__ = handlers;
    const tauri = (window as any).__TAURI__;
    tauri.event.listen = async (name: string, handler: (ev: unknown) => void) => {
      (window as any).__calls__.listen.push(name);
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

async function selectedCount(page: Page): Promise<number> {
  return page.locator('.model-subtab[aria-selected="true"]').count();
}

test.describe("モデル管理: Upscaler サブタブ / アップスケールパネル", () => {
  test.beforeEach(async ({ page }) => {
    await installTauriMock(page);
    await installListenCapture(page);
    await page.goto(indexPath);
    await mockInvokeResponse(page, "list_upscalers", LISTING);
  });

  test("初期は Tagger サブタブが選択済み", async ({ page }) => {
    await page.locator('.ops-tab[data-tab="model"]').click();
    await expect(page.locator("#model-subtab-tagger")).toHaveAttribute("aria-selected", "true");
    await expect(page.locator("#model-subtab-upscaler")).toHaveAttribute("aria-selected", "false");
    await expect(page.locator("#model-subpanel-tagger")).toBeVisible();
    await expect(page.locator("#model-subpanel-upscaler")).toBeHidden();
  });

  test("任意の順で切り替えても aria-selected=true はちょうど 1 つ", async ({ page }) => {
    await page.locator('.ops-tab[data-tab="model"]').click();
    const order = ["upscaler", "upscaler", "tagger", "upscaler", "tagger", "tagger"];
    for (const name of order) {
      await page.locator(`#model-subtab-${name}`).click();
      expect(await selectedCount(page)).toBe(1);
      await expect(page.locator(`#model-subtab-${name}`)).toHaveAttribute("aria-selected", "true");
    }
  });

  test("Upscaler サブタブにカタログ全件が定義順で並び、DL ボタンは Downloadable のみ", async ({ page }) => {
    await page.locator('.ops-tab[data-tab="model"]').click();
    await page.locator("#model-subtab-upscaler").click();
    await page.locator("#upscaler-refresh").click();

    const rows = page.locator("#upscaler-catalog .model-row");
    await expect(rows).toHaveCount(ENTRIES.length);
    const ids = await rows.evaluateAll((els) => els.map((e) => (e as HTMLElement).dataset.upscalerId));
    expect(ids).toEqual(ENTRIES.map((e) => e.id));

    for (const e of ENTRIES) {
      const btn = page.locator(`#upscaler-catalog .model-row[data-upscaler-id="${e.id}"] .model-download-btn`);
      await expect(btn).toHaveCount(e.downloadable ? 1 : 0);
    }
  });

  test("DL 中にサブタブを切り替えて戻っても進捗が残る", async ({ page }) => {
    await page.locator('.ops-tab[data-tab="model"]').click();
    await page.locator("#model-subtab-upscaler").click();
    await page.locator("#upscaler-refresh").click();

    const row = page.locator('#upscaler-catalog .model-row[data-upscaler-id="swinir-4x"]');
    await row.locator(".model-download-btn").click();

    const spawn = await page.evaluate(
      () => (window as any).__calls__.invoke.find((c: any) => c.command === "spawn_upscaler_download")
    );
    expect(spawn.args.upscalerId).toBe("swinir-4x");

    await emit(page, "upscaler://download-progress", {
      operation_id: spawn.args.operationId,
      upscaler_id: "swinir-4x",
      upscaler_name: "SwinIR 4x",
      index: 1,
      count: 1,
      bytes_done: 50,
      bytes_total: 100,
      percent: 42,
      status: "downloading",
      error: null,
    });
    await expect(row.locator(".model-progress-text")).toHaveText("42%");

    await page.locator("#model-subtab-tagger").click();
    await page.locator("#model-subtab-upscaler").click();

    await expect(row.locator(".model-progress-text")).toHaveText("42%");
    await expect(row.locator(".model-progress")).toBeVisible();
    await expect(row.locator(".model-download-btn")).toBeDisabled();
    await expect(row.locator(".model-cancel-btn")).toBeEnabled();
  });

  test("Main select に未取得 Downloadable が disabled でなく「（未取得）」付きで並ぶ", async ({ page }) => {
    await page.locator('.ops-tab[data-tab="upscale"]').click();
    await page.locator("#upscale-refresh").click();

    const options = page.locator("#upscale-main-select option");
    await expect(options).toHaveCount(ENTRIES.length);
    const info = await options.evaluateAll((els) =>
      els.map((e) => ({
        value: (e as HTMLOptionElement).value,
        text: e.textContent || "",
        disabled: (e as HTMLOptionElement).disabled,
      }))
    );
    expect(info.map((o) => o.value)).toEqual(ENTRIES.map((e) => e.id));
    expect(info.every((o) => !o.disabled)).toBe(true);

    for (const e of ENTRIES.filter((x) => x.downloadable)) {
      const o = info.find((i) => i.value === e.id)!;
      expect(o.text).toContain(e.present ? "（取得済み）" : "（未取得）");
    }
    expect(info.some((i) => i.value === "esrgan-4x")).toBe(false);
    const swinir = info.find((i) => i.value === "swinir-4x")!;
    expect(swinir.text).toContain("（未取得）");
  });
});
