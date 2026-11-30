import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import { createRequire } from "node:module";
import { chromium } from "playwright-core";

const require = createRequire(import.meta.url);
const pdfParse = require("pdf-parse");
const mammoth = require("mammoth");

let browserContext = null;
let activePage = null;
let currentProfileDir = null;

function sendJson(obj) {
  process.stdout.write(`${JSON.stringify(obj)}\n`);
}

function sendEvent(event, data) {
  sendJson({ event, data });
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function detectBrowserLaunchOptions() {
  const candidates = [];

  if (process.platform === "win32") {
    const localAppData = process.env.LOCALAPPDATA || "";
    const programFiles = process.env.ProgramFiles || "C:\\Program Files";
    const programFilesX86 =
      process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)";

    const exePaths = [
      path.join(programFilesX86, "Microsoft", "Edge", "Application", "msedge.exe"),
      path.join(programFiles, "Microsoft", "Edge", "Application", "msedge.exe"),
      path.join(programFiles, "Google", "Chrome", "Application", "chrome.exe"),
      path.join(programFilesX86, "Google", "Chrome", "Application", "chrome.exe"),
      path.join(localAppData, "Google", "Chrome", "Application", "chrome.exe"),
    ];

    for (const exe of exePaths) {
      if (exe && fs.existsSync(exe)) {
        candidates.push({ executablePath: exe });
      }
    }
    candidates.push({ channel: "msedge" }, { channel: "chrome" }, {});
  } else {
    candidates.push({ channel: "chrome" }, { channel: "msedge" }, {});
  }

  return candidates;
}

function attachPageListeners(page) {
  page.on("close", () => {
    if (activePage === page && browserContext) {
      const pages = browserContext.pages().filter((p) => !p.isClosed());
      activePage = pages.length > 0 ? pages[pages.length - 1] : null;
    }
  });
}

async function ensureActivePage() {
  if (!browserContext) {
    throw new Error("Trình duyệt chưa được khởi động.");
  }
  const pages = browserContext.pages().filter((p) => !p.isClosed());
  if (pages.length === 0) {
    activePage = await browserContext.newPage();
    attachPageListeners(activePage);
  } else if (!activePage || activePage.isClosed()) {
    activePage = pages[pages.length - 1];
  }
  return activePage;
}

async function cmdParseCv({ filePath }) {
  if (!filePath || !fs.existsSync(filePath)) {
    throw new Error(`Không tìm thấy file CV tại: ${filePath}`);
  }
  const stat = fs.statSync(filePath);
  const ext = path.extname(filePath).toLowerCase();
  let text = "";

  if (ext === ".pdf") {
    const buffer = fs.readFileSync(filePath);
    const parsed = await pdfParse(buffer);
    text = (parsed?.text || "").trim();
  } else if (ext === ".docx") {
    const res = await mammoth.extractRawText({ path: filePath });
    text = (res?.value || "").trim();
  } else {
    text = fs.readFileSync(filePath, "utf8").trim();
  }

  return {
    text,
    fileName: path.basename(filePath),
    sizeBytes: stat.size,
  };
}

async function cmdLaunchBrowser({ profileDir, headless = false }) {
  const resolvedDir = path.resolve(profileDir);
  fs.mkdirSync(resolvedDir, { recursive: true });

  if (browserContext && currentProfileDir === resolvedDir) {
    const page = await ensureActivePage();
    await page.bringToFront().catch(() => {});
    return {
      launched: true,
      reused: true,
      profileDir: resolvedDir,
      url: page.url(),
    };
  }

  if (browserContext) {
    await browserContext.close().catch(() => {});
    browserContext = null;
    activePage = null;
  }

  const baseOptions = {
    headless: Boolean(headless),
    viewport: { width: 1320, height: 860 },
    acceptDownloads: true,
    locale: "en-US",
    args: [
      "--disable-blink-features=AutomationControlled",
      "--no-first-run",
      "--no-default-browser-check",
    ],
  };

  let lastError = null;
  for (const variant of detectBrowserLaunchOptions()) {
    try {
      browserContext = await chromium.launchPersistentContext(resolvedDir, {
        ...baseOptions,
        ...variant,
      });
      break;
    } catch (err) {
      lastError = err;
    }
  }

  if (!browserContext) {
    throw new Error(
      `Không thể khởi động trình duyệt (Edge/Chrome/Chromium): ${String(lastError)}`
    );
  }

  currentProfileDir = resolvedDir;

  await browserContext
    .addInitScript(() => {
      try {
        Object.defineProperty(navigator, "webdriver", {
          get: () => undefined,
        });
      } catch {
        // Ignore if non-configurable
      }
    })
    .catch(() => {});

  browserContext.on("page", (newPage) => {
    attachPageListeners(newPage);
    activePage = newPage;
    sendEvent("tab_opened", { url: newPage.url() });
  });

  browserContext.on("close", () => {
    browserContext = null;
    activePage = null;
    sendEvent("browser_closed", {});
  });

  const existingPages = browserContext.pages().filter((p) => !p.isClosed());
  activePage =
    existingPages.length > 0 ? existingPages[0] : await browserContext.newPage();
  attachPageListeners(activePage);

  return {
    launched: true,
    reused: false,
    profileDir: resolvedDir,
    url: activePage.url(),
  };
}

async function cmdCloseBrowser() {
  if (browserContext) {
    await browserContext.close().catch(() => {});
    browserContext = null;
    activePage = null;
  }
  return { closed: true };
}

async function cmdFocusBrowser() {
  const page = await ensureActivePage();
  await page.bringToFront();
  return { focused: true, url: page.url() };
}

async function cmdNavigate({ url }) {
  const page = await ensureActivePage();
  await page.goto(url, { waitUntil: "domcontentloaded", timeout: 28000 });
  await sleep(1100);
  return {
    url: page.url(),
    title: await page.title().catch(() => ""),
  };
}

async function collectPageObservation(page) {
  await sleep(450);

  const domData = await page.evaluate(() => {
    const FINAL_SUBMIT_RE =
      /\b(submit application|submit your application|send application|send proposal|confirm\s*&\s*apply|complete application|submit cv|apply and submit)\b|(nộp hồ sơ|gửi hồ sơ|hoàn tất ứng tuyển|xác nhận ứng tuyển|nộp đơn ngay|gửi đơn ứng tuyển)/i;

    const SUBMIT_LIKE_RE =
      /\b(submit|apply now|send proposal|confirm\s*&\s*apply|complete application|finish & submit|send application)\b|(nộp hồ sơ|gửi hồ sơ|ứng tuyển ngay|hoàn tất ứng tuyển|nộp cv|gửi đơn)/i;

    const NON_SUBMIT_NAV_RE =
      /\b(next|continue|save\s*&\s*continue|back|previous|cancel|search|filter|sign in|log in|login|register|sign up|tìm kiếm|lọc|tiếp tục|quay lại|đăng nhập|đăng ký)\b/i;

    const oldOverlay = document.getElementById("__jh_som_overlay__");
    if (oldOverlay) oldOverlay.remove();

    document.querySelectorAll("[data-jh-id]").forEach((el) => {
      el.removeAttribute("data-jh-id");
    });

    function collectRoots(root, acc = []) {
      acc.push(root);
      const all = root.querySelectorAll("*");
      for (const el of all) {
        if (el.shadowRoot) {
          collectRoots(el.shadowRoot, acc);
        }
      }
      return acc;
    }

    const roots = collectRoots(document);
    const candidateSet = new Set();
    const selector = [
      "a[href]",
      "button",
      "input",
      "textarea",
      "select",
      "[role='button']",
      "[role='link']",
      "[role='textbox']",
      "[role='combobox']",
      "[role='checkbox']",
      "[role='radio']",
      "[role='tab']",
      "[contenteditable='true']",
      "label[for]",
    ].join(",");

    for (const r of roots) {
      r.querySelectorAll(selector).forEach((el) => candidateSet.add(el));
    }

    const vw = window.innerWidth || 1320;
    const vh = window.innerHeight || 860;

    function isVisible(el) {
      if (!(el instanceof HTMLElement)) return false;
      const style = window.getComputedStyle(el);
      if (
        style.display === "none" ||
        style.visibility === "hidden" ||
        parseFloat(style.opacity || "1") === 0
      ) {
        return false;
      }
      if (el.hasAttribute("disabled") || el.getAttribute("aria-disabled") === "true") {
        return false;
      }
      const rect = el.getBoundingClientRect();
      // Allow hidden file inputs if they belong to an upload wrapper
      const isFile = el.tagName === "INPUT" && el.getAttribute("type") === "file";
      if (!isFile && (rect.width < 4 || rect.height < 4)) {
        return false;
      }
      if (!isFile && (rect.bottom < -40 || rect.top > vh + 120 || rect.right < 0 || rect.left > vw)) {
        return false;
      }
      return true;
    }

    function resolveLabel(el) {
      const parts = [];
      const aria = el.getAttribute("aria-label");
      if (aria) parts.push(aria);

      const labelledBy = el.getAttribute("aria-labelledby");
      if (labelledBy) {
        for (const id of labelledBy.split(/\s+/)) {
          const ref = document.getElementById(id);
          if (ref && ref.innerText) parts.push(ref.innerText);
        }
      }

      if (el.id) {
        try {
          const lbl = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
          if (lbl && lbl.innerText) parts.push(lbl.innerText);
        } catch {
          // Ignore invalid selector
        }
      }

      const closestLabel = el.closest("label");
      if (closestLabel && closestLabel.innerText) {
        parts.push(closestLabel.innerText);
      }

      const placeholder = el.getAttribute("placeholder");
      if (placeholder) parts.push(placeholder);

      const title = el.getAttribute("title");
      if (title) parts.push(title);

      return parts
        .map((s) => s.replace(/\s+/g, " ").trim())
        .filter(Boolean)[0] || "";
    }

    let visibleCount = 0;
    let fileInputCount = 0;
    let formFieldCount = 0;
    let passwordFieldCount = 0;

    const rawItems = [];
    for (const el of candidateSet) {
      if (!isVisible(el)) continue;
      const rect = el.getBoundingClientRect();
      const tag = el.tagName.toLowerCase();
      const type = (el.getAttribute("type") || "").toLowerCase();
      const role = (el.getAttribute("role") || "").toLowerCase();

      if (tag === "input" && type === "hidden") continue;
      if (tag === "input" && type === "file") fileInputCount += 1;
      if (tag === "input" && type === "password") passwordFieldCount += 1;
      if (
        (tag === "input" && !["search", "hidden", "submit", "button"].includes(type)) ||
        tag === "textarea" ||
        tag === "select"
      ) {
        formFieldCount += 1;
      }

      rawItems.push({ el, rect, tag, type, role });
      visibleCount += 1;
    }

    rawItems.sort((a, b) => {
      const dy = Math.round(a.rect.top / 12) - Math.round(b.rect.top / 12);
      if (dy !== 0) return dy;
      return a.rect.left - b.rect.left;
    });

    const limited = rawItems.slice(0, 140);
    const hasApplicationFormContext =
      fileInputCount > 0 || (formFieldCount >= 2 && passwordFieldCount === 0);

    const overlay = document.createElement("div");
    overlay.id = "__jh_som_overlay__";
    overlay.style.cssText =
      "position:fixed;inset:0;pointer-events:none;z-index:2147483647;";

    const elements = [];
    limited.forEach((item, idx) => {
      const id = idx + 1;
      const { el, rect, tag, type, role } = item;
      el.setAttribute("data-jh-id", String(id));

      const rawText = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim().slice(0, 140);
      const label = resolveLabel(el).slice(0, 140);
      const placeholder = (el.getAttribute("placeholder") || "").slice(0, 100);
      const nameAttr = (el.getAttribute("name") || "").slice(0, 80);
      const idAttr = (el.getAttribute("id") || "").slice(0, 80);
      const href = tag === "a" ? (el.getAttribute("href") || "").slice(0, 240) : "";

      let value = "";
      if (type === "password") {
        value = el.value ? "***" : "";
      } else if (tag === "input" || tag === "textarea" || tag === "select") {
        value = String(el.value || "").slice(0, 140);
      } else if (el.isContentEditable) {
        value = (el.innerText || "").slice(0, 140);
      }

      let options = undefined;
      if (tag === "select") {
        options = Array.from(el.options || [])
          .slice(0, 25)
          .map((o) => ({
            value: String(o.value || ""),
            text: String(o.text || "").trim().slice(0, 80),
          }));
      }

      const combinedSignature = [rawText, label, el.getAttribute("value") || "", nameAttr, idAttr]
        .join(" ")
        .trim();

      const isButtonish =
        tag === "button" ||
        role === "button" ||
        (tag === "input" && ["submit", "button"].includes(type)) ||
        (tag === "a" && (role === "button" || /apply|submit|nộp|ứng tuyển/i.test(combinedSignature)));

      const isNavExcluded = NON_SUBMIT_NAV_RE.test(rawText || label);
      const isExplicitFinalSubmit =
        isButtonish && !isNavExcluded && FINAL_SUBMIT_RE.test(combinedSignature);
      const isSubmitLike =
        isButtonish &&
        !isNavExcluded &&
        (isExplicitFinalSubmit ||
          SUBMIT_LIKE_RE.test(combinedSignature) ||
          (type === "submit" && hasApplicationFormContext));

      elements.push({
        id,
        tag,
        role,
        type,
        text: rawText,
        label,
        placeholder,
        value,
        href,
        isFileInput: tag === "input" && type === "file",
        isSubmitLike,
        isExplicitFinalSubmit,
        options,
        rect: {
          x: Math.round(rect.left),
          y: Math.round(rect.top),
          w: Math.round(rect.width),
          h: Math.round(rect.height),
        },
      });

      if (rect.width >= 4 && rect.height >= 4) {
        const badge = document.createElement("div");
        badge.textContent = `[${id}]`;
        const top = Math.max(2, Math.min(vh - 18, rect.top));
        const left = Math.max(2, Math.min(vw - 36, rect.left));
        badge.style.cssText = `position:fixed;top:${top}px;left:${left}px;background:${
          isSubmitLike ? "#dc2626" : "#0f172a"
        };color:${
          isSubmitLike ? "#ffffff" : "#38bdf8"
        };border:1.5px solid ${
          isSubmitLike ? "#fecaca" : "#38bdf8"
        };font:700 11px/1.2 monospace;padding:1px 4px;border-radius:4px;box-shadow:0 2px 5px rgba(0,0,0,0.65);`;
        overlay.appendChild(badge);
      }
    });

    document.documentElement.appendChild(overlay);

    const bodyText = (document.body?.innerText || "")
      .replace(/\n{3,}/g, "\n\n")
      .trim()
      .slice(0, 12000);

    const captchaDetected = Boolean(
      document.querySelector(
        "iframe[src*='recaptcha'], iframe[src*='hcaptcha'], iframe[src*='turnstile'], .g-recaptcha, .h-captcha, .cf-turnstile, [data-sitekey]"
      ) ||
        /verify you are human|checking your browser|are you a robot|security check|captcha/i.test(
          bodyText.slice(0, 2500)
        )
    );

    const loginWallDetected =
      passwordFieldCount > 0 ||
      (/\/(login|signin|sign-in|auth|oauth)/i.test(location.pathname) &&
        /sign in|log in|đăng nhập/i.test(bodyText.slice(0, 2000)));

    const modalDetected = Boolean(
      document.querySelector(
        "[role='dialog'][aria-modal='true'], .modal.show, .modal-backdrop"
      )
    );

    return {
      url: location.href,
      title: document.title || "",
      elements,
      visibleText: bodyText,
      hasApplicationFormContext,
      captchaDetected,
      loginWallDetected,
      modalDetected,
      totalVisibleInteractive: visibleCount,
    };
  });

  let screenshotB64 = "";
  try {
    const buf = await page.screenshot({ type: "jpeg", quality: 72 });
    screenshotB64 = buf.toString("base64");
  } finally {
    await page
      .evaluate(() => {
        const overlay = document.getElementById("__jh_som_overlay__");
        if (overlay) overlay.remove();
      })
      .catch(() => {});
  }

  let ariaSnapshot = "";
  try {
    ariaSnapshot = await page.locator("body").ariaSnapshot({ timeout: 3000 });
    if (ariaSnapshot.length > 6000) {
      ariaSnapshot = ariaSnapshot.slice(0, 6000);
    }
  } catch {
    ariaSnapshot = "";
  }

  const tabs = await Promise.all(
    (browserContext ? browserContext.pages() : [page])
      .filter((p) => !p.isClosed())
      .map(async (p, idx) => ({
        index: idx,
        url: p.url(),
        title: await p.title().catch(() => ""),
        active: p === page,
      }))
  );

  return {
    ...domData,
    ariaSnapshot,
    screenshotB64,
    tabs,
  };
}

async function cmdObserve() {
  const page = await ensureActivePage();
  return await collectPageObservation(page);
}

async function inspectElementSubmitRisk(page, elementId) {
  return await page.evaluate((id) => {
    const el = document.querySelector(`[data-jh-id="${id}"]`);
    if (!el) return { found: false };

    const FINAL_SUBMIT_RE =
      /\b(submit application|submit your application|send application|send proposal|confirm\s*&\s*apply|complete application|submit cv|apply and submit)\b|(nộp hồ sơ|gửi hồ sơ|hoàn tất ứng tuyển|xác nhận ứng tuyển|nộp đơn ngay|gửi đơn ứng tuyển)/i;
    const SUBMIT_LIKE_RE =
      /\b(submit|apply now|send proposal|confirm\s*&\s*apply|complete application|finish & submit|send application)\b|(nộp hồ sơ|gửi hồ sơ|ứng tuyển ngay|hoàn tất ứng tuyển|nộp cv|gửi đơn)/i;
    const NON_SUBMIT_NAV_RE =
      /\b(next|continue|save\s*&\s*continue|back|previous|cancel|search|filter|sign in|log in|login|register|sign up|tìm kiếm|lọc|tiếp tục|quay lại|đăng nhập|đăng ký)\b/i;

    const text = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim();
    const aria = el.getAttribute("aria-label") || "";
    const val = el.getAttribute("value") || "";
    const nameAttr = el.getAttribute("name") || "";
    const idAttr = el.getAttribute("id") || "";
    const type = (el.getAttribute("type") || "").toLowerCase();
    const tag = el.tagName.toLowerCase();
    const role = (el.getAttribute("role") || "").toLowerCase();

    const sig = [text, aria, val, nameAttr, idAttr].join(" ").trim();
    const isNav = NON_SUBMIT_NAV_RE.test(text || aria);

    const fileInputs = document.querySelectorAll("input[type='file']").length;
    const visibleFields = Array.from(
      document.querySelectorAll("input, textarea, select")
    ).filter((f) => {
      const t = (f.getAttribute("type") || "").toLowerCase();
      if (["hidden", "search", "submit", "button", "password"].includes(t)) return false;
      const r = f.getBoundingClientRect();
      return r.width > 4 && r.height > 4;
    }).length;
    const inFormCtx = fileInputs > 0 || visibleFields >= 2;

    const isButtonish =
      tag === "button" ||
      role === "button" ||
      (tag === "input" && ["submit", "button"].includes(type)) ||
      tag === "a";

    const isExplicitFinal = isButtonish && !isNav && FINAL_SUBMIT_RE.test(sig);
    const isSubmitRisk =
      isButtonish &&
      !isNav &&
      (isExplicitFinal ||
        (inFormCtx && (SUBMIT_LIKE_RE.test(sig) || type === "submit")));

    return {
      found: true,
      text: text || aria || val,
      isExplicitFinal,
      isSubmitRisk,
      inFormCtx,
    };
  }, elementId);
}

async function setInputValueCleanly(locator, text, clearFirst = true) {
  await locator.scrollIntoViewIfNeeded().catch(() => {});
  await locator.click({ timeout: 5000 }).catch(() => {});
  if (clearFirst) {
    await locator.fill("").catch(async () => {
      await locator.press("Control+a").catch(() => {});
      await locator.press("Backspace").catch(() => {});
    });
  }
  try {
    await locator.fill(String(text));
  } catch {
    await locator.type(String(text), { delay: 18 });
  }
}

async function cmdAct({ action, cvFilePath, explicitUserApprovedSubmit = false }) {
  const page = await ensureActivePage();
  const prevUrl = page.url();

  if (!action || !action.type) {
    throw new Error("Thiếu action.type");
  }

  switch (action.type) {
    case "navigate": {
      await page.goto(action.url, { waitUntil: "domcontentloaded", timeout: 28000 });
      await sleep(1100);
      return { ok: true, prevUrl, newUrl: page.url() };
    }

    case "click": {
      const risk = await inspectElementSubmitRisk(page, action.elementId);
      if (!risk.found) {
        throw new Error(`Không tìm thấy phần tử [${action.elementId}] trên trang.`);
      }

      // HARD PRE-SUBMIT GATE: NEVER click final submit unless explicitly approved by user
      if ((risk.isExplicitFinal || risk.isSubmitRisk) && explicitUserApprovedSubmit !== true) {
        return {
          ok: false,
          blockedByPreSubmitGate: true,
          elementText: risk.text,
          reason:
            "HARD_PRE_SUBMIT_GATE: Đã chặn click nút nộp hồ sơ cuối cùng để chờ người dùng duyệt.",
        };
      }

      const loc = page.locator(`[data-jh-id="${action.elementId}"]`).first();
      await loc.scrollIntoViewIfNeeded().catch(() => {});
      await loc.click({ timeout: 7000 });
      await sleep(900);
      const current = await ensureActivePage();
      return { ok: true, prevUrl, newUrl: current.url() };
    }

    case "type": {
      const loc = page.locator(`[data-jh-id="${action.elementId}"]`).first();
      await setInputValueCleanly(loc, action.text ?? "", action.clearFirst !== false);
      if (action.pressEnter) {
        await loc.press("Enter");
        await sleep(1000);
      } else {
        await sleep(350);
      }
      const current = await ensureActivePage();
      return { ok: true, prevUrl, newUrl: current.url() };
    }

    case "select": {
      const loc = page.locator(`[data-jh-id="${action.elementId}"]`).first();
      await loc.scrollIntoViewIfNeeded().catch(() => {});
      const targetVal = String(action.valueOrLabel ?? "");
      const tagName = await loc.evaluate((el) => el.tagName.toLowerCase()).catch(() => "");
      if (tagName === "select") {
        try {
          await loc.selectOption({ label: targetVal });
        } catch {
          await loc.selectOption({ value: targetVal });
        }
      } else {
        await loc.click({ timeout: 5000 });
        await sleep(400);
        await page.getByText(targetVal, { exact: false }).first().click({ timeout: 4000 });
      }
      await sleep(450);
      return { ok: true, prevUrl, newUrl: page.url() };
    }

    case "upload_cv": {
      if (!cvFilePath || !fs.existsSync(cvFilePath)) {
        throw new Error(`Không tìm thấy file CV trên máy để upload: ${cvFilePath}`);
      }
      const loc = page.locator(`[data-jh-id="${action.elementId}"]`).first();
      const isDirectFileInput = await loc
        .evaluate((el) => el.tagName === "INPUT" && el.getAttribute("type") === "file")
        .catch(() => false);

      if (isDirectFileInput) {
        await loc.setInputFiles(cvFilePath);
      } else {
        // Handle custom upload button opening OS file chooser
        const chooserPromise = page.waitForEvent("filechooser", { timeout: 6000 });
        await loc.scrollIntoViewIfNeeded().catch(() => {});
        await loc.click({ timeout: 6000 });
        try {
          const chooser = await chooserPromise;
          await chooser.setFiles(cvFilePath);
        } catch {
          // Fallback: check if clicking revealed an input[type=file]
          const fileInputs = page.locator("input[type='file']");
          if ((await fileInputs.count()) > 0) {
            await fileInputs.first().setInputFiles(cvFilePath);
          } else {
            throw new Error("Không bắt được hộp thoại chọn file CV trên trang.");
          }
        }
      }
      await sleep(1200);
      return { ok: true, prevUrl, newUrl: page.url(), uploadedFile: path.basename(cvFilePath) };
    }

    case "scroll": {
      const dir = action.direction === "up" ? -1 : 1;
      const amount = Number(action.amount) || 520;
      await page.mouse.wheel(0, dir * amount);
      await sleep(500);
      return { ok: true, prevUrl, newUrl: page.url() };
    }

    case "press_key": {
      await page.keyboard.press(action.key || "Escape");
      await sleep(450);
      return { ok: true, prevUrl, newUrl: page.url() };
    }

    case "go_back": {
      await page.goBack({ waitUntil: "domcontentloaded", timeout: 15000 }).catch(() => {});
      await sleep(800);
      return { ok: true, prevUrl, newUrl: page.url() };
    }

    case "switch_tab": {
      const pages = browserContext.pages().filter((p) => !p.isClosed());
      const idx = Number(action.index) || 0;
      if (!pages[idx]) {
        throw new Error(`Không tồn tại tab index ${idx}`);
      }
      activePage = pages[idx];
      await activePage.bringToFront();
      await sleep(400);
      return { ok: true, prevUrl, newUrl: activePage.url() };
    }

    default:
      throw new Error(`Action không được hỗ trợ: ${action.type}`);
  }
}

async function cmdApproveAndSubmit({
  submitElementId,
  fieldEdits = [],
  explicitUserApprovedSubmit,
}) {
  if (explicitUserApprovedSubmit !== true) {
    throw new Error("HARD_PRE_SUBMIT_GATE: Thiếu xác nhận trực tiếp từ người dùng.");
  }
  const page = await ensureActivePage();

  // Apply any user-edited answers/cover letter right before clicking Submit
  for (const edit of fieldEdits) {
    if (!edit.elementId || edit.value == null) continue;
    const loc = page.locator(`[data-jh-id="${edit.elementId}"]`).first();
    if ((await loc.count()) > 0) {
      await setInputValueCleanly(loc, String(edit.value), true);
      await sleep(200);
    }
  }

  let submitLoc = null;
  if (submitElementId) {
    const byId = page.locator(`[data-jh-id="${submitElementId}"]`).first();
    if ((await byId.count()) > 0) {
      submitLoc = byId;
    }
  }

  if (!submitLoc) {
    // Re-locate submit button defensively if DOM re-rendered while waiting
    submitLoc = page
      .locator(
        "button[type='submit'], input[type='submit'], button:has-text('Submit'), button:has-text('Nộp hồ sơ'), button:has-text('Apply')"
      )
      .first();
  }

  if (!submitLoc || (await submitLoc.count()) === 0) {
    throw new Error("Không tìm thấy nút Submit trên trang hiện tại để nộp.");
  }

  await submitLoc.scrollIntoViewIfNeeded().catch(() => {});
  await submitLoc.click({ timeout: 8000 });
  await sleep(2200);

  const afterObs = await collectPageObservation(page);
  return {
    submitted: true,
    url: afterObs.url,
    title: afterObs.title,
    screenshotB64: afterObs.screenshotB64,
  };
}

const handlers = {
  ping: async () => ({ pong: true, pid: process.pid }),
  parse_cv: cmdParseCv,
  launch_browser: cmdLaunchBrowser,
  close_browser: cmdCloseBrowser,
  focus_browser: cmdFocusBrowser,
  navigate: cmdNavigate,
  observe: cmdObserve,
  act: cmdAct,
  approve_and_submit: cmdApproveAndSubmit,
};

const rl = readline.createInterface({
  input: process.stdin,
  crlfDelay: Infinity,
});

rl.on("line", async (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;

  let req;
  try {
    req = JSON.parse(trimmed);
  } catch (err) {
    process.stderr.write(`Invalid JSON line: ${String(err)}\n`);
    return;
  }

  const { id, cmd, params } = req;
  const handler = handlers[cmd];
  if (!handler) {
    sendJson({ id, ok: false, error: `Unknown command: ${cmd}` });
    return;
  }

  try {
    const result = await handler(params || {});
    sendJson({ id, ok: true, result });
  } catch (err) {
    sendJson({ id, ok: false, error: err?.message || String(err) });
  }
});

process.on("SIGINT", async () => {
  await cmdCloseBrowser().catch(() => {});
  process.exit(0);
});

process.on("SIGTERM", async () => {
  await cmdCloseBrowser().catch(() => {});
  process.exit(0);
});
