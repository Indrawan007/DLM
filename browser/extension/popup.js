// Popup setelan ekstensi DLM.
//
// Sengaja mandiri: halaman ekstensi bisa memanggil `sendNativeMessage`
// sendiri, jadi popup tidak perlu meminta bantuan background untuk sekadar
// mengecek apakah DLM hidup. Yang dipakai bersama hanyalah kunci penyimpanan
// (`takeover`), supaya perubahan di sini langsung terbaca oleh background.

const NATIVE_HOST = "com.dlm.downloader";
// Sama dengan ACK_TIMEOUT_MS di background.js.
const PING_TIMEOUT_MS = 1200;

const toggle = document.getElementById("takeover");
const status = document.getElementById("status");

function setStatus(text, kind) {
    status.textContent = text;
    status.className = kind || "";
}

function storageGet(defaults) {
    return new Promise((resolve) => {
        try {
            chrome.storage.local.get(defaults, (value) => {
                resolve(Object.assign({}, defaults, value || {}));
            });
        } catch (_) {
            resolve(Object.assign({}, defaults));
        }
    });
}

function storageSet(values) {
    try {
        chrome.storage.local.set(values, () => {});
    } catch (_) {}
}

// Balasan DLM untuk ping: host asli menjawab lewat socket dan meneruskan
// {"status":"ok"}. Timeout pendek supaya popup tidak menggantung saat DLM
// tidak berjalan — kasus yang paling sering.
function ping() {
    return new Promise((resolve) => {
        let settled = false;
        const finish = (value) => {
            if (!settled) {
                settled = true;
                resolve(value);
            }
        };
        const timer = setTimeout(() => finish(null), PING_TIMEOUT_MS);
        try {
            chrome.runtime.sendNativeMessage(NATIVE_HOST, { ping: true }, (response) => {
                clearTimeout(timer);
                // `lastError` wajib dibaca di dalam callback.
                finish(chrome.runtime.lastError ? null : response);
            });
        } catch (_) {
            clearTimeout(timer);
            finish(null);
        }
    });
}

async function init() {
    const settings = await storageGet({ takeover: true });
    toggle.checked = !!settings.takeover;
    toggle.addEventListener("change", () => {
        storageSet({ takeover: toggle.checked });
    });

    const response = await ping();
    if (response && response.status === "ok") {
        setStatus("DLM aktif — siap menerima unduhan.", "ok");
    } else {
        setStatus("DLM tidak terdeteksi. Jalankan `dlm` di terminal.", "bad");
    }
}

init();
