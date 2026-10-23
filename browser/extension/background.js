// DLM Download Manager — background service worker (Chrome) / event page (Firefox)
// Mengirim URL download ke aplikasi DLM via native messaging.

const NATIVE_HOST = "com.dlm.downloader";
const MENU_ID = "dlm-download";

// Buat context menu saat install/update. Tetap buat di startup juga (best-effort)
// karena MV3 service worker bisa restart tanpa onInstalled → menu hilang.
function ensureMenu() {
    chrome.contextMenus.removeAll(() => {
        chrome.contextMenus.create({
            id: MENU_ID,
            title: "Download with DLM",
            contexts: ["link"]
        }, () => { if (chrome.runtime.lastError) {} }); // ignore duplicate id
    });
}
chrome.runtime.onInstalled.addListener(ensureMenu);
// Startup best-effort: jika sudah ada, removeAll+create aman karena ignore error
try { ensureMenu(); } catch (_) {}

chrome.contextMenus.onClicked.addListener((info) => {
    if (info.menuItemId === MENU_ID && info.linkUrl) {
        sendToDLM(info.linkUrl, info.pageUrl);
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

function sendToDLM(url, referer) {
    const message = { url: url };
    // pageUrl = halaman tempat link diklik. DLM meneruskannya sebagai header
    // Referer, karena banyak situs menolak request tanpa itu (hotlink
    // protection) dengan 403 walau URL-nya sah. Hanya http(s) yang dikirim;
    // pageUrl seperti about:blank atau chrome-extension:// tidak berguna.
    if (referer && /^https?:\/\//i.test(referer)) {
        message.referer = referer;
    }
    chrome.runtime.sendNativeMessage(NATIVE_HOST, message, (response) => {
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
