// DLM Download Manager — content script
//
// Mencari <video> yang sumbernya berkas http(s) langsung, lalu menempelkan
// tombol "Download with DLM" di sudut player. Klik tombol mengirim URL ke
// background.js, yang menambahkan cookie sesi dan meneruskannya ke aplikasi
// DLM lewat native messaging.
//
// Batas yang DISENGAJA:
//
// - Stream `blob:` / Media Source Extensions (HLS, DASH) tidak ditangani di
//   sini. URL blob hanya berarti di dalam proses browser dan tidak bisa
//   diunduh dari luar; menampilkannya sebagai tombol hanya menghasilkan
//   unduhan yang gagal.
// - Tidak ada unduhan yang mulai sendiri. Deteksi otomatis, klik tidak.
//   Ini mengikuti sikap DLM pada `clipboard_auto_add` (default mati):
//   menyalin atau membuka sesuatu tidak boleh diam-diam memicu unduhan.
// - Video ber-DRM (Widevine/PlayReady/EME) tidak pernah muncul sebagai
//   kandidat: sumbernya tidak pernah berupa URL http biasa.

(function () {
    "use strict";

    // Suntikan ganda terjadi kalau ekstensi diperbarui saat halaman masih
    // terbuka (dunia terisolasi baru, DOM lama). Penandanya ditaruh di DOM,
    // bukan di `window`, karena DOM yang bertahan antar-suntikan.
    if (document.documentElement.hasAttribute("data-dlm-video-ready")) {
        return;
    }
    document.documentElement.setAttribute("data-dlm-video-ready", "1");

    const SETTINGS_KEY = "dlmVideoSettings";
    const DEFAULTS = {
        enabled: true,
        minDurationSecs: 10,
        minWidthPx: 200,
        disabledSites: []
    };
    // Halaman dengan banyak video tidak boleh berubah jadi papan tombol.
    const MAX_BUTTONS = 4;
    // Tombol hanya muncul kalau videonya benar-benar terlihat, bukan cuma
    // lewat satu pixel di tepi viewport.
    const MIN_VISIBLE_RATIO = 0.35;
    const SYNC_INTERVAL_MS = 500;
    // Media event tidak bubble, jadi dipasang capture pada document.
    const MEDIA_EVENTS = [
        "loadedmetadata",
        "loadeddata",
        "durationchange",
        "play",
        "emptied"
    ];

    let settings = normalize(DEFAULTS);
    // Map (bukan WeakMap) supaya bisa diiterasi saat membersihkan semua
    // tombol. Entri yang video-nya sudah lepas dari dokumen dibuang tiap
    // sync, jadi tidak tumbuh selamanya.
    const tracked = new Map();

    const ICON =
        '<svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">' +
        '<path fill="currentColor" d="M12 3a1 1 0 0 1 1 1v8.6l2.3-2.3a1 1 0 1 1 ' +
        '1.4 1.4l-4 4a1 1 0 0 1-1.4 0l-4-4a1 1 0 0 1 1.4-1.4L11 12.6V4a1 1 0 0 1 ' +
        '1-1ZM5 19a1 1 0 0 1 1-1h12a1 1 0 1 1 0 2H6a1 1 0 0 1-1-1Z"/></svg>';

    const BUTTON_CSS = [
        ".dlm-btn{",
        "all:initial;box-sizing:border-box;display:inline-flex;align-items:center;",
        "gap:6px;padding:6px 10px;border-radius:6px;cursor:pointer;",
        "font:600 12px/1.2 system-ui,-apple-system,'Segoe UI',Roboto,sans-serif;",
        "color:#fff;background:#0b7285;border:1px solid rgba(0,0,0,.35);",
        "box-shadow:0 2px 8px rgba(0,0,0,.35);opacity:.92;",
        "}",
        ".dlm-btn:hover{opacity:1;background:#0c8599;}",
        ".dlm-btn:focus-visible{outline:2px solid #fff;outline-offset:1px;}"
    ].join("");

    function isHttpUrl(value) {
        return (
            typeof value === "string" &&
            !/[\u0000-\u001f\u007f-\u009f]/.test(value) &&
            /^https?:\/\//i.test(value)
        );
    }

    // Nilai storage berasal dari pengguna sendiri, tapi tetap diperlakukan
    // sebagai masukan: dijepit ke rentang wajar supaya config yang rusak
    // tidak mematikan fitur diam-diam atau membuat tombol raksasa.
    function normalize(value) {
        const source = value && typeof value === "object" ? value : {};
        const duration = Number(source.minDurationSecs);
        const width = Number(source.minWidthPx);
        const sites = Array.isArray(source.disabledSites) ? source.disabledSites : [];
        return {
            enabled: source.enabled !== false,
            minDurationSecs:
                Number.isFinite(duration) && duration >= 0
                    ? Math.min(duration, 3600)
                    : DEFAULTS.minDurationSecs,
            minWidthPx:
                Number.isFinite(width) && width > 0 ? Math.min(width, 4096) : DEFAULTS.minWidthPx,
            disabledSites: sites.filter(isString).map(lowerHost).slice(0, 200)
        };
    }

    function isString(value) {
        return typeof value === "string";
    }

    function lowerHost(value) {
        return value.trim().toLowerCase().replace(/^\.+/, "").replace(/\/.*$/, "");
    }

    function siteBlocked() {
        const host = location.hostname.toLowerCase();
        if (!host) {
            return false;
        }
        return settings.disabledSites.some(function (site) {
            return site !== "" && (site === host || host.endsWith("." + site));
        });
    }

    // URL video yang bisa diunduh langsung, atau null.
    function directSource(video) {
        const active = video.currentSrc || video.src || "";
        if (isHttpUrl(active)) {
            return active;
        }
        // Sudah ada sumber yang dimuat tapi bukan http(s) — artinya blob:/MSE
        // atau data:. Tidak ada yang bisa ditawarkan dari luar browser.
        if (active) {
            return null;
        }
        // Belum ada yang dimuat (metadata belum siap): periksa <source> anak.
        const sources = video.querySelectorAll("source");
        for (let i = 0; i < sources.length; i++) {
            if (isHttpUrl(sources[i].src)) {
                return sources[i].src;
            }
        }
        return null;
    }

    function visibleRatio(rect) {
        const width = Math.min(rect.right, window.innerWidth) - Math.max(rect.left, 0);
        const height = Math.min(rect.bottom, window.innerHeight) - Math.max(rect.top, 0);
        if (width <= 0 || height <= 0) {
            return 0;
        }
        const area = rect.width * rect.height;
        return area > 0 ? (width * height) / area : 0;
    }

    // Saring video hiasan: iklan, avatar, pratinjau kecil. Tanpa ini tombol
    // muncul di tempat yang tidak diinginkan user dan fiturnya dimatikan.
    function worthOffering(video, rect) {
        if (rect.width < settings.minWidthPx || rect.height < 100) {
            return false;
        }
        // `duration` bernilai NaN sebelum metadata dimuat — jangan ditolak
        // hanya karena belum tahu; sync berikutnya akan menilai ulang.
        const duration = video.duration;
        if (Number.isFinite(duration) && duration > 0 && duration < settings.minDurationSecs) {
            return false;
        }
        return true;
    }

    function createButton(url) {
        const host = document.createElement("div");
        host.setAttribute("data-dlm-overlay", "");
        // `all:initial` memutuskan pewarisan dari CSS halaman. Shadow root
        // menutup dua arah: CSS halaman tidak bisa merusak tombol, dan CSS
        // tombol tidak bocor ke halaman.
        host.style.cssText = "all:initial;position:fixed;z-index:2147483647;";
        const shadow = host.attachShadow({ mode: "closed" });

        const style = document.createElement("style");
        style.textContent = BUTTON_CSS;
        shadow.appendChild(style);

        const button = document.createElement("button");
        button.type = "button";
        button.className = "dlm-btn";
        button.title = "Kirim video ini ke DLM";
        // innerHTML dengan string konstan milik ekstensi sendiri — tidak ada
        // data halaman yang masuk ke sini.
        button.innerHTML = ICON + "<span>Download with DLM</span>";
        button.addEventListener("click", function (event) {
            event.preventDefault();
            event.stopPropagation();
            send(url);
        });
        shadow.appendChild(button);

        document.documentElement.appendChild(host);
        return { host: host, button: button, url: url };
    }

    function place(entry, rect) {
        const width = entry.button.offsetWidth || 170;
        const margin = 8;
        const left = Math.max(
            margin,
            Math.min(rect.right - width - margin, window.innerWidth - width - margin)
        );
        const top = Math.max(margin, Math.min(rect.top + margin, window.innerHeight - 32));
        entry.host.style.left = Math.round(left) + "px";
        entry.host.style.top = Math.round(top) + "px";
    }

    function removeEntry(entry) {
        if (entry && entry.host && entry.host.parentNode) {
            entry.host.parentNode.removeChild(entry.host);
        }
    }

    function forget(video) {
        const entry = tracked.get(video);
        if (!entry) {
            return;
        }
        tracked.delete(video);
        removeEntry(entry);
    }

    function forgetAll() {
        tracked.forEach(removeEntry);
        tracked.clear();
    }

    function send(url) {
        // Di dalam iframe, location.href dan document.title adalah milik
        // frame itu — dan justru itu yang benar: Referer untuk video di
        // iframe adalah URL iframe-nya, bukan URL halaman induk.
        const message = {
            type: "dlm-video",
            url: url,
            referer: location.href,
            filename_hint: typeof document.title === "string" ? document.title : ""
        };
        try {
            chrome.runtime.sendMessage(message, function (response) {
                // lastError WAJIB dibaca walau tidak dipakai: kalau tidak,
                // Chrome mencetak "message port closed" ke console halaman.
                if (chrome.runtime.lastError) {
                    console.warn("DLM:", chrome.runtime.lastError.message);
                    return;
                }
                if (response && response.ok) {
                    console.log("DLM: video dikirim ke aplikasi");
                } else {
                    console.warn("DLM: video tidak terkirim", response);
                }
            });
        } catch (error) {
            // Konteks ekstensi tidak valid lagi (ekstensi diperbarui atau
            // dimatikan saat halaman masih terbuka). Melempar error ke
            // halaman jauh lebih buruk daripada mencatat lalu diam.
            console.warn("DLM:", error);
        }
    }

    function sync() {
        pruneDetached();

        if (!settings.enabled || siteBlocked()) {
            forgetAll();
            return;
        }

        const videos = document.querySelectorAll("video");
        const candidates = [];
        for (let i = 0; i < videos.length; i++) {
            const video = videos[i];
            const url = directSource(video);
            const rect = video.getBoundingClientRect();
            if (
                !url ||
                !worthOffering(video, rect) ||
                visibleRatio(rect) < MIN_VISIBLE_RATIO
            ) {
                forget(video);
                continue;
            }
            candidates.push({ video: video, url: url, rect: rect, area: rect.width * rect.height });
        }

        // Video terbesar di viewport yang dapat tombol lebih dulu.
        candidates.sort(function (a, b) {
            return b.area - a.area;
        });
        const chosen = new Set(candidates.slice(0, MAX_BUTTONS));
        candidates.forEach(function (candidate) {
            if (!chosen.has(candidate)) {
                forget(candidate.video);
            }
        });

        chosen.forEach(function (candidate) {
            let entry = tracked.get(candidate.video);
            if (!entry || entry.url !== candidate.url) {
                // Sumbernya berganti (user pindah kualitas, atau player
                // memuat ulang) — tombol lama menunjuk URL yang sudah basi.
                forget(candidate.video);
                entry = createButton(candidate.url);
                tracked.set(candidate.video, entry);
            }
            place(entry, candidate.rect);
        });
    }

    function pruneDetached() {
        tracked.forEach(function (entry, video) {
            if (!video.isConnected) {
                tracked.delete(video);
                removeEntry(entry);
            }
        });
    }

    let frame = 0;
    function schedule() {
        if (frame) {
            return;
        }
        frame = requestAnimationFrame(function () {
            frame = 0;
            sync();
        });
    }

    function loadSettings() {
        if (!chrome.storage || !chrome.storage.sync) {
            schedule();
            return;
        }
        try {
            chrome.storage.sync.get(SETTINGS_KEY, function (stored) {
                if (!chrome.runtime.lastError && stored && stored[SETTINGS_KEY]) {
                    settings = normalize(stored[SETTINGS_KEY]);
                }
                schedule();
            });
            chrome.storage.onChanged.addListener(function (changes, area) {
                if (area !== "sync" || !changes[SETTINGS_KEY]) {
                    return;
                }
                settings = normalize(changes[SETTINGS_KEY].newValue || DEFAULTS);
                schedule();
            });
        } catch (error) {
            console.warn("DLM:", error);
            schedule();
        }
    }

    // Permintaan dari popup.js (panel yang terbuka saat ikon toolbar diklik).
    // Balasannya ikut membawa referer dan judul dari frame INI, bukan dari
    // tab: untuk video di dalam iframe, Referer yang benar adalah URL
    // iframe-nya.
    //
    // BATAS: pesan dari popup disiarkan ke semua frame dan frame yang menjawab
    // LEBIH DULU yang menang. Untuk video di dalam iframe, frame utama bisa
    // menjawab "tidak ada" lebih dulu — tombol overlay di dalam player tetap
    // jalur yang paling andal, karena ia menempel pada frame tempat video
    // berada dan tidak perlu ditanya.
    chrome.runtime.onMessage.addListener(function (message, sender, sendResponse) {
        if (!message || message.type !== "dlm-video-query") {
            return false;
        }
        const found = currentCandidate();
        sendResponse(
            found
                ? {
                      url: found,
                      referer: location.href,
                      filename_hint: typeof document.title === "string" ? document.title : ""
                  }
                : { url: null }
        );
        return false;
    });

    // URL video terbesar di frame ini yang bisa diunduh langsung, atau null.
    // Dipakai jalur "klik ikon toolbar" — cadangan kalau tombol overlay
    // tertutup elemen halaman atau user lebih suka lewat toolbar.
    function currentCandidate() {
        const videos = document.querySelectorAll("video");
        let best = null;
        for (let i = 0; i < videos.length; i++) {
            const url = directSource(videos[i]);
            if (!url) {
                continue;
            }
            const rect = videos[i].getBoundingClientRect();
            const area = rect.width * rect.height;
            if (!best || area > best.area) {
                best = { url: url, area: area };
            }
        }
        return best ? best.url : null;
    }

    MEDIA_EVENTS.forEach(function (type) {
        // capture: true — media event tidak bubble, jadi listener pada
        // document hanya melihatnya kalau dipasang di fase capture.
        document.addEventListener(type, schedule, true);
    });
    window.addEventListener("scroll", schedule, { capture: true, passive: true });
    window.addEventListener("resize", schedule, { passive: true });
    document.addEventListener("fullscreenchange", schedule);
    document.addEventListener("DOMContentLoaded", schedule);

    // Perubahan DOM dan atribut `src`. Perubahan yang dibuat ekstensi sendiri
    // (menambah/menghapus host tombol) ikut teramati, tapi sync berikutnya
    // tidak mengubah apa pun lagi, jadi tidak ada putaran tak berujung.
    // Atribut `style` sengaja tidak diamati: tombol dipindah setiap frame
    // lewat style, dan mengamatinya akan membuat observer memicu dirinya.
    const observer = new MutationObserver(schedule);
    observer.observe(document.documentElement, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ["src"]
    });

    // Catch-all untuk perubahan yang tidak memicu event apa pun (mis. ukuran
    // video berubah karena CSS halaman).
    setInterval(schedule, SYNC_INTERVAL_MS);

    loadSettings();
    sync();
})();
