// Page zoom: ⌘+ (and ⌘=), ⌘− and ⌘0 as pressed keys, kept for the site in
// every tab and not carried to another site; in a terminal they size its text.
const S = () => t.state();
const F = t.F;
const press = (key) => t.invoke("debug_ctrl_key", { key, command: true });
const zooms = async () => (await t.invoke("get_prefs")).pageZoom;
const eval_ = (id, js) => t.invoke("debug_eval", { label: `tab-${id}`, js });
// The page's width in its own pixels, told through its title.
let asked = 0;
async function width(id) {
  const mark = `w${++asked}:`;
  await eval_(id, `document.title = "${mark}" + innerWidth`);
  await t.until(() => S().tabs.find((x) => x.id === id)?.title.startsWith(mark), "read the page's width");
  return Number(S().tabs.find((x) => x.id === id).title.slice(mark.length));
}
const near = (a, b) => Math.abs(a - b) <= 2;
const opened = (id, title) => t.until(() => { const x = S().tabs.find((x) => x.id === id); return x?.title === title && !x.loading; }, `${title} opens`);

const page = await t.invoke("new_tab", { url: `${F}/page2.html` });
await opened(page, "Fixture Page 2");
const full = await width(page);
await press("+");
await t.until(async () => (await zooms()).localhost === 1.1, "⌘+ zooms in");
await press("=");
await t.until(async () => (await zooms()).localhost === 1.25, "and so does ⌘=");
await t.until(async () => near(await width(page), full / 1.25), "the page lays out at 125%");

const second = await t.invoke("new_tab", { url: `${F}/page2.html?second` });
await opened(second, "Fixture Page 2");
await t.until(async () => near(await width(second), full / 1.25), "a new tab on the site opens at 125%");
await eval_(second, `location.href = "${F.replace("localhost", "127.0.0.1")}/page2.html"`);
await t.until(() => S().tabs.find((x) => x.id === second)?.url.includes("127.0.0.1"), "on to another site");
await opened(second, "Fixture Page 2");
await t.until(async () => near(await width(second), full), "which is at 100%");
await press("-");
await t.until(async () => (await zooms())["127.0.0.1"] === 0.9, "⌘− zooms it out");
await t.assert((await zooms()).localhost === 1.25, "and not the first site");

await t.invoke("activate_tab", { id: page });
await t.until(() => S().active === page, "back on the first tab");
await press("0");
await t.until(async () => !("localhost" in (await zooms())), "⌘0 goes back to actual size");
await t.until(async () => near(await width(page), full), "at its full width");

const term = await t.invoke("new_terminal");
await t.until(() => S().active === term, "in a terminal");
await t.until(async () => (await t.read("term", `window.__termText(${term})`).catch(() => "")).length > 0, "its shell starts", 15000);
const font = async () => JSON.parse(await t.read("term", `JSON.stringify(window.__termFont(${term}) ?? null)`))?.size;
await t.until(async () => (await font()) === 13, "text at 13px");
await press("+");
await t.until(async () => (await font()) === 14, "⌘+ makes the terminal's text bigger");
await press("-");
await press("-");
await t.until(async () => (await font()) === 12, "⌘− twice, smaller");
await press("0");
await t.until(async () => (await font()) === 13, "⌘0, normal");
await t.assert(Object.keys(await zooms()).join() === "127.0.0.1", "without zooming a page");
