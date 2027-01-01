package dev.nikgob.music

import android.Manifest
import android.app.Activity
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.widget.Toast
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.lifecycle.Lifecycle
import java.io.File
import java.io.FileInputStream
import java.util.Locale
import java.util.concurrent.atomic.AtomicInteger

/**
 * Seamless Android APK self-updater using [PackageInstaller.Session] (with
 * automatic `ACTION_MANAGE_UNKNOWN_APP_SOURCES` permission resume on `onResume`
 * and `FileProvider` `ACTION_VIEW` fallback only if session creation fails).
 *
 * Errors are logged via [Log.w] and surfaced with a readable toast instead of
 * silently dumping the user to GitHub in a browser.
 */
object UpdateInstaller {
    private const val TAG = "NikgobUpdater"
    internal const val ACTION_INSTALL_RESULT = "dev.nikgob.music.ACTION_UPDATE_INSTALL_RESULT"
    private const val EXTRA_APK_PATH = "apk_path"
    private const val INSTALL_GUARD_TIMEOUT_MS = 30_000L
    private const val PENDING_APK_TTL_MS = 15 * 60 * 1000L
    private const val PREFS_NAME = "nikgob_updater"
    private const val PENDING_APK_PATH_KEY = "pendingApkPath"
    private const val PENDING_APK_SAVED_AT_KEY = "pending_apk_saved_at_ms"
    private const val CHANNEL_UPDATES_ID = "nikgob_updates"
    private const val UPDATE_CONFIRM_NOTIFICATION_ID = 4723
    private const val NO_ACTIVE_SESSION = -1
    private const val SESSION_STARTING = -2

    private val mainHandler = Handler(Looper.getMainLooper())
    private val activeSessionId = AtomicInteger(NO_ACTIVE_SESSION)

    @Volatile
    private var installStartedAtMs: Long = 0L

    @Volatile
    private var pendingApkPath: String? = null

    fun installOrOpen(activity: MainActivity, path: String, fallbackUrl: String) {
        clearPersistedPending(activity.applicationContext)
        if (path.isEmpty()) {
            if (fallbackUrl.startsWith("https://") || fallbackUrl.startsWith("http://")) {
                NativeBridge.openExternalUrl(fallbackUrl)
            } else {
                Log.w(TAG, "installOrOpen called with empty path and invalid fallbackUrl='$fallbackUrl'")
            }
            return
        }

        val apk = File(path)
        if (!isAllowedApkFile(activity.applicationContext, apk)) {
            Log.w(TAG, "APK file missing, empty, or outside allowed update directories: '$path'")
            showToast(
                activity.applicationContext,
                localized(
                    ru = "Файл обновления не найден. Попробуйте скачать ещё раз.",
                    en = "Update APK file is missing. Please try downloading again.",
                ),
            )
            return
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !activity.packageManager.canRequestPackageInstalls()) {
            pendingApkPath = apk.absolutePath
            persistPending(activity.applicationContext, apk.absolutePath)
            Log.i(TAG, "REQUEST_INSTALL_PACKAGES not granted yet; opening unknown-sources settings for ${apk.absolutePath}")
            showToast(
                activity.applicationContext,
                localized(
                    ru = "Разрешите установку обновлений — установка продолжится автоматически",
                    en = "Allow installing updates — installation will resume automatically",
                ),
            )
            try {
                val settingsIntent = Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:${activity.packageName}"),
                )
                activity.startActivity(settingsIntent)
            } catch (t: Throwable) {
                clearPersistedPending(activity.applicationContext)
                Log.w(TAG, "Failed to open ACTION_MANAGE_UNKNOWN_APP_SOURCES settings", t)
                showToast(
                    activity.applicationContext,
                    localized(
                        ru = "Не удалось открыть настройки разрешения установки",
                        en = "Could not open install-unknown-apps settings",
                    ),
                )
            }
            return
        }

        clearPersistedPending(activity.applicationContext)
        startSessionInstall(activity, apk)
    }

    /**
     * Called from [MainActivity.onResume] so granting "Install unknown apps"
     * in Android Settings automatically resumes the pending APK installation
     * without requiring the user to tap Install a second time.
     */
    fun onActivityResumed(activity: MainActivity) {
        val appContext = activity.applicationContext
        val queued = pendingApkPath ?: loadPending(appContext) ?: return
        val savedAt = appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getLong(PENDING_APK_SAVED_AT_KEY, 0L)
        if (savedAt <= 0L || System.currentTimeMillis() - savedAt >= PENDING_APK_TTL_MS) {
            clearPersistedPending(appContext)
            return
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !activity.packageManager.canRequestPackageInstalls()) {
            clearPersistedPending(appContext)
            Log.i(TAG, "Returned from Settings without unknown-sources permission; clearing pending APK")
            showToast(
                activity.applicationContext,
                localized(
                    ru = "Разрешение на установку обновлений не выдано",
                    en = "Permission to install updates was not granted",
                ),
            )
            return
        }

        clearPersistedPending(appContext)
        val apk = File(queued)
        if (!isAllowedApkFile(appContext, apk)) {
            Log.w(TAG, "Pending APK vanished before resume: '$queued'")
            showToast(
                activity.applicationContext,
                localized(
                    ru = "Файл обновления не найден. Попробуйте скачать ещё раз.",
                    en = "Update APK file is missing. Please try downloading again.",
                ),
            )
            return
        }

        Log.i(TAG, "Permission granted; auto-resuming APK install for ${apk.absolutePath}")
        startSessionInstall(activity, apk)
    }

    private fun tryAcquireInstallSlot(appContext: Context, nowMs: Long): Boolean {
        val current = activeSessionId.get()
        if (current == NO_ACTIVE_SESSION) {
            if (activeSessionId.compareAndSet(NO_ACTIVE_SESSION, SESSION_STARTING)) {
                installStartedAtMs = nowMs
                return true
            }
            return false
        }

        if (nowMs - installStartedAtMs < INSTALL_GUARD_TIMEOUT_MS) {
            Log.i(TAG, "Ignoring duplicate install request while session $current is active")
            return false
        }

        if (current == SESSION_STARTING) {
            Log.i(TAG, "Ignoring duplicate install request while session startup is still in progress")
            return false
        }

        if (activeSessionId.compareAndSet(current, SESSION_STARTING)) {
            runCatching { appContext.packageManager.packageInstaller.abandonSession(current) }
            installStartedAtMs = nowMs
            Log.w(TAG, "Previous install session $current timed out; starting fresh session")
            return true
        }
        return false
    }

    private fun clearActiveSession(sessionId: Int) {
        activeSessionId.compareAndSet(sessionId, NO_ACTIVE_SESSION)
    }

    private fun abandonAndClearSession(appContext: Context, sessionId: Int) {
        if (sessionId >= 0) {
            runCatching { appContext.packageManager.packageInstaller.abandonSession(sessionId) }
        }
        clearActiveSession(sessionId)
        cancelUpdateNotification(appContext)
    }

    private fun startSessionInstall(activity: MainActivity, apk: File) {
        val appContext = activity.applicationContext
        if (!tryAcquireInstallSlot(appContext, System.currentTimeMillis())) {
            return
        }
        cancelUpdateNotification(appContext)

        val canonicalApk = runCatching { apk.canonicalFile }.getOrDefault(apk)
        Log.i(TAG, "Starting PackageInstaller session for ${canonicalApk.absolutePath} (${canonicalApk.length()} bytes)")

        Thread(
            {
                try {
                    commitPackageInstallerSession(appContext, canonicalApk)
                } catch (t: Throwable) {
                    activeSessionId.compareAndSet(SESSION_STARTING, NO_ACTIVE_SESSION)
                    Log.w(TAG, "PackageInstaller session failed; attempting FileProvider ACTION_VIEW fallback", t)
                    mainHandler.post {
                        val active = NativeBridge.currentActivity() ?: activity
                        fallbackViewInstall(active, canonicalApk)
                    }
                }
            },
            "nikgob-apk-install",
        ).start()
    }

    private fun commitPackageInstallerSession(appContext: Context, apk: File) {
        val installer = appContext.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(appContext.packageName)
            setSize(apk.length())
            setInstallReason(PackageManager.INSTALL_REASON_USER)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                setRequestUpdateOwnership(true)
            }
        }

        val sessionId = try {
            installer.createSession(params)
        } catch (t: Throwable) {
            activeSessionId.compareAndSet(SESSION_STARTING, NO_ACTIVE_SESSION)
            throw t
        }
        activeSessionId.compareAndSet(SESSION_STARTING, sessionId)
        installStartedAtMs = System.currentTimeMillis()

        var session: PackageInstaller.Session? = null
        try {
            session = installer.openSession(sessionId)
            session.openWrite("base.apk", 0L, apk.length()).use { out ->
                FileInputStream(apk).use { input ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        val read = input.read(buf)
                        if (read <= 0) break
                        out.write(buf, 0, read)
                    }
                }
                session.fsync(out)
            }

            // Explicit component intent is required with FLAG_MUTABLE on Android 14+ (targetSdk 35).
            val callbackIntent = Intent(appContext, UpdateInstallReceiver::class.java).apply {
                action = ACTION_INSTALL_RESULT
                putExtra(EXTRA_APK_PATH, apk.absolutePath)
                putExtra(PackageInstaller.EXTRA_SESSION_ID, sessionId)
            }
            val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
            } else {
                PendingIntent.FLAG_UPDATE_CURRENT
            }
            val pendingIntent = PendingIntent.getBroadcast(
                appContext,
                sessionId,
                callbackIntent,
                flags,
            )
            session.commit(pendingIntent.intentSender)
            Log.i(TAG, "Committed PackageInstaller sessionId=$sessionId")
        } catch (t: Throwable) {
            val abandoned = session?.let { runCatching { it.abandon() }.isSuccess } ?: false
            if (!abandoned) {
                runCatching { installer.abandonSession(sessionId) }
            }
            clearActiveSession(sessionId)
            throw t
        } finally {
            runCatching { session?.close() }
        }
    }

    private fun fallbackViewInstall(activity: Activity, apk: File) {
        try {
            val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.fileprovider", apk)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            activity.startActivity(intent)
        } catch (t: Throwable) {
            Log.w(TAG, "FileProvider ACTION_VIEW fallback failed for ${apk.absolutePath}", t)
            showToast(
                activity.applicationContext,
                localized(
                    ru = "Не удалось запустить установку обновления: ${t.localizedMessage ?: t.javaClass.simpleName}",
                    en = "Failed to launch update installer: ${t.localizedMessage ?: t.javaClass.simpleName}",
                ),
            )
        }
    }

    internal fun onInstallResult(context: Context, intent: Intent) {
        val sessionId = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, NO_ACTIVE_SESSION)
        val currentActive = activeSessionId.get()
        if (sessionId == NO_ACTIVE_SESSION || (currentActive != NO_ACTIVE_SESSION && sessionId != currentActive)) {
            Log.w(
                TAG,
                "Ignoring stale or mismatched install result for sessionId=$sessionId (active=$currentActive)",
            )
            return
        }

        val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
        val statusMessage = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE).orEmpty()

        when (status) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                // Keep activeSessionId guarded until a terminal result arrives (or the session ends).
                if (activeSessionId.compareAndSet(NO_ACTIVE_SESSION, sessionId)) {
                    installStartedAtMs = System.currentTimeMillis()
                }
                val confirmIntent: Intent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_INTENT)
                }
                if (confirmIntent == null) {
                    Log.w(TAG, "STATUS_PENDING_USER_ACTION received without EXTRA_INTENT for sessionId=$sessionId")
                    abandonAndClearSession(context.applicationContext, sessionId)
                    showToast(
                        context.applicationContext,
                        localized(
                            ru = "Система не вернула экран подтверждения установки",
                            en = "System did not provide an install confirmation prompt",
                        ),
                    )
                    return
                }
                mainHandler.post {
                    try {
                        val active = NativeBridge.currentActivity()
                        if (active != null && !active.isFinishing && !active.isDestroyed &&
                            active.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)
                        ) {
                            active.startActivity(confirmIntent)
                        } else {
                            val appContext = context.applicationContext
                            val nm = appContext.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                            ensureUpdatesChannel(appContext, nm)
                            if (!nm.areNotificationsEnabled() ||
                                (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                                    ContextCompat.checkSelfPermission(appContext, Manifest.permission.POST_NOTIFICATIONS) !=
                                        PackageManager.PERMISSION_GRANTED)
                            ) {
                                abandonAndClearSession(appContext, sessionId)
                                return@post
                            }
                            val notificationIntent = confirmIntent.apply {
                                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                            }
                            val pendingIntent = PendingIntent.getActivity(
                                appContext,
                                sessionId,
                                notificationIntent,
                                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
                            )
                            val notification = androidx.core.app.NotificationCompat.Builder(appContext, CHANNEL_UPDATES_ID)
                                .setSmallIcon(R.drawable.ic_notification)
                                .setContentTitle(appContext.getString(R.string.update_confirm_title))
                                .setContentText(appContext.getString(R.string.update_confirm_text))
                                .setContentIntent(pendingIntent)
                                .setAutoCancel(true)
                                .setPriority(androidx.core.app.NotificationCompat.PRIORITY_HIGH)
                                .build()
                            try {
                                nm.notify(UPDATE_CONFIRM_NOTIFICATION_ID, notification)
                            } catch (t: Throwable) {
                                Log.w(TAG, "Failed to post install confirmation notification", t)
                                abandonAndClearSession(appContext, sessionId)
                            }
                        }
                    } catch (t: Throwable) {
                        Log.w(TAG, "Failed to launch PackageInstaller confirmation intent for sessionId=$sessionId", t)
                        abandonAndClearSession(context.applicationContext, sessionId)
                        showToast(
                            context.applicationContext,
                            localized(
                                ru = "Не удалось открыть подтверждение установки",
                                en = "Could not open install confirmation dialog",
                            ),
                        )
                    }
                }
            }

            PackageInstaller.STATUS_SUCCESS -> {
                cancelUpdateNotification(context.applicationContext)
                clearActiveSession(sessionId)
                deleteAllowedApk(context.applicationContext, intent.getStringExtra(EXTRA_APK_PATH))
                Log.i(TAG, "APK update installed successfully (sessionId=$sessionId)")
            }

            PackageInstaller.STATUS_FAILURE_ABORTED -> {
                abandonAndClearSession(context.applicationContext, sessionId)
                Log.i(TAG, "APK installation aborted by user (sessionId=$sessionId): $statusMessage")
            }

            else -> {
                abandonAndClearSession(context.applicationContext, sessionId)
                if (status == PackageInstaller.STATUS_FAILURE_INVALID) {
                    deleteAllowedApk(context.applicationContext, intent.getStringExtra(EXTRA_APK_PATH))
                }
                Log.w(TAG, "APK installation failed (sessionId=$sessionId): status=$status message='$statusMessage'")
                val readable = describeFailure(status, statusMessage)
                showToast(context.applicationContext, readable)
            }
        }
    }

    private fun describeFailure(status: Int, rawMessage: String): String {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
            status == PackageInstaller.STATUS_FAILURE_TIMEOUT
        ) {
            return localized(
                ru = "Установка обновления превысила время ожидания",
                en = "Update installation timed out",
            )
        }
        return when (status) {
            PackageInstaller.STATUS_FAILURE_CONFLICT -> localized(
                ru = "Конфликт подписи APK с установленной версией",
                en = "APK signature conflicts with the installed version",
            )
            PackageInstaller.STATUS_FAILURE_STORAGE -> localized(
                ru = "Недостаточно свободной памяти для установки обновления",
                en = "Not enough storage space to install the update",
            )
            PackageInstaller.STATUS_FAILURE_INCOMPATIBLE -> localized(
                ru = "Пакет обновления несовместим с этим устройством",
                en = "Update package is incompatible with this device",
            )
            PackageInstaller.STATUS_FAILURE_INVALID -> localized(
                ru = "Повреждённый файл APK. Попробуйте скачать ещё раз.",
                en = "Invalid APK package. Please try downloading again.",
            )
            PackageInstaller.STATUS_FAILURE_BLOCKED -> localized(
                ru = "Установка обновления заблокирована системой",
                en = "Update installation was blocked by the system",
            )
            else -> {
                val detail = rawMessage.trim().take(120)
                if (detail.isNotEmpty()) {
                    localized(
                        ru = "Ошибка установки обновления: $detail",
                        en = "Update installation failed: $detail",
                    )
                } else {
                    localized(
                        ru = "Ошибка установки обновления (код $status)",
                        en = "Update installation failed (status $status)",
                    )
                }
            }
        }
    }

    private fun localized(ru: String, en: String): String {
        val lang = (NativeBridge.safeAppLocaleCode() ?: Locale.getDefault().language)
            .substringBefore('-')
            .substringBefore('_')
            .lowercase(Locale.ROOT)
        return if (lang == "ru" || lang == "uk" || lang == "be") ru else en
    }

    private fun persistPending(context: Context, path: String) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE).edit()
            .putString(PENDING_APK_PATH_KEY, path)
            .putLong(PENDING_APK_SAVED_AT_KEY, System.currentTimeMillis())
            .commit()
    }

    private fun loadPending(context: Context): String? =
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(PENDING_APK_PATH_KEY, null)

    private fun clearPersistedPending(context: Context) {
        pendingApkPath = null
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE).edit()
            .remove(PENDING_APK_PATH_KEY)
            .remove(PENDING_APK_SAVED_AT_KEY)
            .apply()
    }

    internal fun isAllowedApkFile(appContext: Context, file: File): Boolean {
        val canonical = runCatching { file.canonicalFile }.getOrNull() ?: return false
        if (!canonical.isFile || canonical.length() <= 0L || !canonical.name.endsWith(".apk", ignoreCase = true)) {
            return false
        }
        val roots = listOf(
            File(appContext.cacheDir, "updates"),
            File(appContext.filesDir, "updates"),
        ).mapNotNull { runCatching { it.canonicalFile }.getOrNull() }
        return roots.any { root ->
            val prefix = root.path.trimEnd(File.separatorChar) + File.separator
            canonical.path.startsWith(prefix)
        }
    }

    private fun deleteAllowedApk(context: Context, path: String?) {
        if (path.isNullOrBlank()) return
        val file = File(path)
        if (isAllowedApkFile(context, file)) {
            runCatching { file.canonicalFile.delete() }
        }
    }

    private fun ensureUpdatesChannel(context: Context, nm: NotificationManager) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            nm.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_UPDATES_ID,
                    context.getString(R.string.channel_updates_name),
                    NotificationManager.IMPORTANCE_HIGH,
                ).apply {
                    description = context.getString(R.string.channel_updates_desc)
                },
            )
        }
    }

    private fun cancelUpdateNotification(context: Context) {
        runCatching {
            (context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager)
                .cancel(UPDATE_CONFIRM_NOTIFICATION_ID)
        }
    }

    private fun showToast(appContext: Context, text: String) {
        mainHandler.post {
            try {
                Toast.makeText(appContext, text, Toast.LENGTH_LONG).show()
            } catch (t: Throwable) {
                Log.w(TAG, "Failed to display toast '$text'", t)
            }
        }
    }
}

/**
 * Receives [PackageInstaller.Session.commit] status broadcasts for in-app updates.
 */
class UpdateInstallReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent?) {
        if (intent == null || intent.action != UpdateInstaller.ACTION_INSTALL_RESULT) {
            return
        }
        if (!intent.hasExtra(PackageInstaller.EXTRA_SESSION_ID)) {
            Log.w("NikgobUpdater", "Ignoring install result broadcast without EXTRA_SESSION_ID")
            return
        }
        UpdateInstaller.onInstallResult(context, intent)
    }
}
