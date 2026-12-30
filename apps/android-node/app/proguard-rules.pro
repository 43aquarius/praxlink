# Keep Shizuku AIDL, UserService, and provider bindings
-keep class com.forgedock.node.shizuku.** { *; }
-keep interface com.forgedock.node.shizuku.** { *; }
-keep class rikka.shizuku.** { *; }
-keep interface rikka.shizuku.** { *; }
-keep class * implements android.os.IInterface { *; }
-keep class * extends android.os.Binder { *; }

# Keep Android entry points & services
-keep public class * extends android.app.Service
-keep public class * extends android.accessibilityservice.AccessibilityService
-keep public class * extends android.service.notification.NotificationListenerService
-keep public class * extends android.content.BroadcastReceiver

# OkHttp & Kotlin Coroutines safety
-dontwarn okhttp3.**
-dontwarn okio.**
-dontwarn javax.annotation.**
-dontwarn org.conscrypt.**
-dontwarn org.bouncycastle.**
-dontwarn org.openjsse.**
-keepnames class kotlinx.coroutines.internal.MainDispatcherFactory {}
-keepnames class kotlinx.coroutines.CoroutineExceptionHandler {}
