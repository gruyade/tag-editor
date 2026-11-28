import { test, expect, type Page } from "@playwright/test";
import path from "path";
import { installTauriMock, mockInvokeResponse, getInvokeCalls } from "./tauri-mock";

const indexPath = "file://" + path.resolve(__dirname, "../../frontend/index.html");

// Main_Upscaler を選べる最小の一覧（present=true の Lanczos を既定選択させる）。
const LISTING = {
  entries: [
    { id: "lanczos", display_name: "Lanczos", scale: 4, downloadable: false, present: true, check_error: null, converter_available: false },
  ],
  selection_order: ["lanczos"],
  model_dir_present: true,
};

/** アップスケールパネルを開き、Input_Folder・Output_Folder・Scale_To を設定する。 */
async function openScaleToPanel(page: Page): Promise<void> {
  await mockInvokeResponse(page, "list_upscalers", LISTING);
  await page.locator('.ops-tab[data-tab="upscale"]').click();
  await expect(page.locator("#upscale-main-select")).toHaveValue("lanczos");
  await page.locator("#upscale-source-input").check();
  await page.locator("#upscale-input-folder").fill("C:\\mock\\in");
  await page.locator("#upscale-output-folder").fill("C:\\mock\\out");
  await page.locator("#upscale-mode-to").check();
}

async function startUpscaleCalls(page: Page) {
  return (await getInvokeCalls(page)).filter((c) => c.command === "start_upscale");
}

test.describe("フォルダアップスケール: Scale_To の 0 許容と Crop_To_Fit 連動", () => {
  test.beforeEach(async ({ page }) => {
    await installTauriMock(page);
    await page.goto(indexPath);
    await openScaleToPanel(page);
  });

  test("目標幅を 0 にすると Crop_To_Fit が disabled になる", async ({ page }) => {
    await expect(page.locator("#upscale-crop")).toBeEnabled();
    await page.locator("#upscale-target-w").fill("0");
    await expect(page.locator("#upscale-crop")).toBeDisabled();
    await expect(page.locator("#upscale-crop")).not.toBeChecked();
  });

  test("両方 0 で実行するとインラインエラーが出て start_upscale は呼ばれない", async ({ page }) => {
    await page.locator("#upscale-target-w").fill("0");
    await page.locator("#upscale-target-h").fill("0");
    await page.locator("#upscale-run").click();
    await expect(page.locator("#upscale-to-error")).toBeVisible();
    expect(await startUpscaleCalls(page)).toHaveLength(0);
  });

  test("0 を解除すると Crop_To_Fit が再び有効化され以前のチェック状態が復元される", async ({ page }) => {
    await page.locator("#upscale-crop").check();
    await page.locator("#upscale-target-h").fill("0");
    await expect(page.locator("#upscale-crop")).toBeDisabled();
    await expect(page.locator("#upscale-crop")).not.toBeChecked();

    await page.locator("#upscale-target-h").fill("1024");
    await expect(page.locator("#upscale-crop")).toBeEnabled();
    await expect(page.locator("#upscale-crop")).toBeChecked();
    await expect(page.locator("#upscale-to-error")).toBeHidden();
  });

  test("片方 0 で実行すると crop_to_fit は false で送信される", async ({ page }) => {
    await page.locator("#upscale-crop").check();
    await page.locator("#upscale-target-w").fill("512");
    await page.locator("#upscale-target-h").fill("0");
    await page.locator("#upscale-run").click();

    await expect.poll(async () => (await startUpscaleCalls(page)).length).toBe(1);
    const call = (await startUpscaleCalls(page))[0];
    const mode = (call.args as any).request.mode;
    expect(mode.scale_to.target_w).toBe(512);
    expect(mode.scale_to.target_h).toBe(0);
    expect(mode.scale_to.crop_to_fit).toBe(false);
  });
});
