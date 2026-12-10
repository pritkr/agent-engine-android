# Keep JNI native methods in AgentForegroundService
-keepclasseswithmembernames class dev.agentengine.host.AgentForegroundService {
    native <methods>;
}
