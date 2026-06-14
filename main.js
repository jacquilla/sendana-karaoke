const { app, BrowserWindow, ipcMain, session, screen } = require("electron");
const express = require("express");
const ytSearch = require("yt-search");
const os = require("os");
const path = require("path");

let controllerWindow;
let playerWindow;
let currentQueue = [];
let currentVolume = 100; // MENYIMPAN STATUS VOLUME GLOBAL (0-100)

function getLocalIP() {
  const interfaces = os.networkInterfaces();
  for (const name of Object.keys(interfaces)) {
    for (const iface of interfaces[name]) {
      if (iface.family === "IPv4" && !iface.internal) return iface.address;
    }
  }
  return "127.0.0.1";
}
const serverIP = getLocalIP();
const PORT = 3000;

const appExpress = express();
appExpress.use(express.json());
appExpress.use(express.static(__dirname)); // Izinkan kirim asset gambar (logo.png)

appExpress.get("/", (req, res) => {
  res.sendFile(path.join(__dirname, "remote.html"));
});

appExpress.get("/api/search", async (req, res) => {
  try {
    const q = req.query.q;
    if (!q) return res.json([]);
    const r = await ytSearch(q);
    const results = r.videos.slice(0, 15).map((v) => ({
      id: v.videoId,
      title: v.title,
      thumb: v.thumbnail,
      timestamp: v.timestamp,
    }));
    res.json(results);
  } catch (e) {
    res.json([]);
  }
});

// Kirim data antrean sekalian dengan persentase volume ke HP
appExpress.get("/api/status", (req, res) => {
  res.json({ queue: currentQueue, volume: currentVolume });
});

appExpress.post("/api/action", (req, res) => {
  const { action, payload } = req.body;
  if (action === "add-song" && controllerWindow) {
    controllerWindow.webContents.send("remote-add-song", payload);
  } else if (action === "control") {
    if (payload === "next" && controllerWindow) {
      controllerWindow.webContents.send("remote-next-song");
    } else if (playerWindow) {
      playerWindow.webContents.send("control-player", payload);
    }
  } else if (action === "move-song" && controllerWindow) {
    controllerWindow.webContents.send("remote-move-song", payload);
  } else if (action === "delete-song" && controllerWindow) {
    controllerWindow.webContents.send("remote-delete-song", payload);
  }
  res.json({ success: true });
});

appExpress.listen(PORT, () => {
  console.log(`Server Remote: http://${serverIP}:${PORT}`);
});

// PERBAIKAN DI SINI: Forward data antrean ke layar Player untuk HUD
ipcMain.on("sync-queue", (event, queueData) => {
  currentQueue = queueData;
  // Baris baru: Mengirim data antrean ke player.html secara real-time
  if (playerWindow) playerWindow.webContents.send("sync-queue", queueData);
});
ipcMain.on("song-ended", () => {
  if (controllerWindow) controllerWindow.webContents.send("song-ended");
});

// MENERIMA UPDATE VOLUME DARI PLAYER, LALU KIRIM KE CONTROLLER PC
ipcMain.on("volume-changed", (event, vol) => {
  currentVolume = vol;
  if (controllerWindow)
    controllerWindow.webContents.send("volume-updated", vol);
});

function createWindows() {
  session.defaultSession.webRequest.onBeforeRequest(
    {
      urls: [
        "*://*.doubleclick.net/*",
        "*://*.googlesyndication.com/*",
        "*://*.youtube.com/api/stats/ads*",
        "*://*.youtube.com/pagead/*",
      ],
    },
    (details, callback) => {
      callback({ cancel: true });
    },
  );

  const displays = screen.getAllDisplays();
  const externalDisplay = displays.find(
    (display) => display.bounds.x !== 0 || display.bounds.y !== 0,
  );

  controllerWindow = new BrowserWindow({
    width: 1100,
    height: 750,
    title: "Sendana Control Station",
    icon: path.join(__dirname, "sendana-logo.ico"),
    webPreferences: {
      nodeIntegration: true,
      contextIsolation: false,
      webviewTag: true,
    },
  });
  controllerWindow.loadFile("controller.html");
  controllerWindow.webContents.on("did-finish-load", () => {
    controllerWindow.webContents.send(
      "server-ip",
      `http://${serverIP}:${PORT}`,
    );
  });

  let playerX = 0,
    playerY = 0;
  if (externalDisplay) {
    playerX = externalDisplay.bounds.x;
    playerY = externalDisplay.bounds.y;
  }

  playerWindow = new BrowserWindow({
    x: playerX,
    y: playerY,
    width: 800,
    height: 600,
    title: "Sendana Player Stage",
    icon: path.join(__dirname, "sendana-logo.png"),
    fullscreen: !!externalDisplay,
    webPreferences: {
      nodeIntegration: true,
      contextIsolation: false,
      webviewTag: true,
    },
  });
  playerWindow.loadFile("player.html");
}

app.whenReady().then(createWindows);
ipcMain.on("play-video", (event, videoId) => {
  if (playerWindow) playerWindow.webContents.send("play-video", videoId);
});
ipcMain.on("control-player", (event, action) => {
  if (playerWindow) playerWindow.webContents.send("control-player", action);
});
