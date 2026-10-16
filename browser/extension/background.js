// DLM Download Manager — background service worker (Chrome) / event page (Firefox)
// Mengirim URL download ke aplikasi DLM via native messaging.

const NATIVE_HOST = "com.dlm.downloader";
const MENU_ID = "dlm-download";

// Buat context menu saat ekstensi di-install / di-update.
// PENTING: jangan panggil contextMenus.create() di top level — menu bersifat
// persist, sehingga setiap service worker Chrome dibangunkan ulang akan
// memunculkan error "Cannot create item with duplicate id".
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

// Opsional: intercept SEMUA download browser dan paksa lewat DLM.
// Hapus komentar blok di bawah untuk mengaktifkan.
// chrome.downloads.onDeterminingFilename.addListener((item) => {
//     if (item.url.startsWith("http")) {
//         chrome.downloads.cancel(item.id);
//         chrome.downloads.erase({ id: item.id });
//         sendToDLM(item.url);
//     }
// });

function sendToDLM(url) {
    chrome.runtime.sendNativeMessage(NATIVE_HOST, { url: url }, (response) => {
        if (chrome.runtime.lastError) {
            // Host tidak terinstall, manifest salah, atau koneksi putus
            console.error("DLM:", chrome.runtime.lastError.message);
            notify("DLM", "Gagal menghubungi DLM: " + chrome.runtime.lastError.message);
            return;
        }
        console.log("DLM:", response);
        if (response && response.status === "ok") {
            notify("Terkirim ke DLM", shorten(url));
        } else {
            const msg = (response && response.msg) || "respons tidak dikenal";
            notify("DLM", "Gagal: " + msg);
        }
    });
}

function notify(title, message) {
    if (!chrome.notifications) return;
    chrome.notifications.create({
        type: "basic",
        iconUrl: chrome.runtime.getURL("icons/icon-96.png"),
        title: title,
        message: message
    });
}

function shorten(s) {
    return s.length > 120 ? s.slice(0, 117) + "..." : s;
}
