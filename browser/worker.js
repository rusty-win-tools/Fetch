chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({
    id: "fetch-link", title: "Send link to Rusty Fetch", contexts: ["link"],
    targetUrlPatterns: ["https://*/*", "http://*/*"]
  });
  chrome.contextMenus.create({
    id: "fetch-page", title: "Send page address to Rusty Fetch", contexts: ["page"],
    documentUrlPatterns: ["https://*/*", "http://*/*"]
  });
});

chrome.contextMenus.onClicked.addListener(info => {
  const url = info.menuItemId === "fetch-link" ? info.linkUrl : info.pageUrl;
  chrome.runtime.sendNativeMessage("com.rusty.fetch", { url }, response => {
    const error = chrome.runtime.lastError;
    const ok = !error && response?.ok;
    chrome.action.setBadgeText({ text: ok ? "OK" : "!" });
    chrome.action.setBadgeBackgroundColor({ color: ok ? "#00635c" : "#9c3636" });
    chrome.action.setTitle({ title: ok ? "Review in Rusty Fetch" :
      "Check the extension ID in Rusty Fetch > Browser. Use a public HTTP or HTTPS link." });
  });
});
