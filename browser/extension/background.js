// Send context-menu link downloads to the local DLM native-messaging host.
const NATIVE_HOST = "com.dlm.downloader";
const MENU_ID = "dlm-download";

chrome.runtime.onInstalled.addListener(() => {
    chrome.contextMenus.removeAll(() => {
        chrome.contextMenus.create({
            id: MENU_ID,
            title: "Download with DLM",
            contexts: ["link"]
        });
    });
});

chrome.contextMenus.onClicked.addListener((info) => {
    if (info.menuItemId === MENU_ID && info.linkUrl) {
        sendToDLM(info.linkUrl);
    }
});

function sendToDLM(url) {
    try {
        const parsed = new URL(url);
        if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
            console.error("DLM: only HTTP(S) links are supported");
            return;
        }

        chrome.runtime.sendNativeMessage(NATIVE_HOST, { url }, (response) => {
            if (chrome.runtime.lastError) {
                console.error("DLM:", chrome.runtime.lastError.message);
                return;
            }
            if (!response || response.status !== "ok") {
                console.error("DLM:", response?.msg || "No response from DLM");
                return;
            }
            console.info("DLM: download queued");
        });
    } catch (error) {
        console.error("DLM error:", error);
    }
}
