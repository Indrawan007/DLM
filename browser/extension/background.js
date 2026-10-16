// Intercept downloads & send to DLM via native messaging
const NATIVE_HOST = "com.dlm.downloader";

// Context menu: right-click link → "Download with DLM"
chrome.contextMenus.create({
    id: "dlm-download",
    title: "Download with DLM",
    contexts: ["link"]
});

chrome.contextMenus.onClicked.addListener((info, tab) => {
    if (info.menuItemId === "dlm-download" && info.linkUrl) {
        sendToDLM(info.linkUrl);
    }
});

// Intercept all downloads (optional, uncomment to enable)
// chrome.downloads.onCreated.addListener((item) => {
//     if (item.url.startsWith("http")) {
//         chrome.downloads.cancel(item.id);
//         sendToDLM(item.url);
//     }
// });

function sendToDLM(url) {
    const message = JSON.stringify({ url: url });
    try {
        chrome.runtime.sendNativeMessage(NATIVE_HOST, { url: url }, (response) => {
            if (chrome.runtime.lastError) {
                console.error("DLM:", chrome.runtime.lastError.message);
            } else {
                console.log("DLM:", response);
            }
        });
    } catch (e) {
        console.error("DLM error:", e);
    }
}
