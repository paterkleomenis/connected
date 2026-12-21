package com.connected.app.sync

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.NetworkSpecifier
import android.net.wifi.aware.AttachCallback
import android.net.wifi.aware.DiscoverySession
import android.net.wifi.aware.DiscoverySessionCallback
import android.net.wifi.aware.PeerHandle
import android.net.wifi.aware.PublishConfig
import android.net.wifi.aware.PublishDiscoverySession
import android.net.wifi.aware.SubscribeConfig
import android.net.wifi.aware.SubscribeDiscoverySession
import android.net.wifi.aware.WifiAwareNetworkInfo
import android.net.wifi.aware.WifiAwareNetworkSpecifier
import android.net.wifi.aware.WifiAwareSession
import android.net.wifi.aware.WifiAwareManager as AndroidWifiAwareManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.annotation.RequiresPermission
import uniffi.connected_ffi.DiscoveredDevice
import uniffi.connected_ffi.getLocalDevice
import uniffi.connected_ffi.injectAwareSocket
import uniffi.connected_ffi.injectProximityDevice
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.nio.ByteBuffer
import java.nio.charset.StandardCharsets
import java.util.Base64
import java.util.concurrent.ConcurrentHashMap
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

@RequiresApi(29)
class ConnectedWifiAwareManager(private val context: Context) {

    companion object {
        private const val TAG = "WifiAwareManager"
        private const val SERVICE_TYPE = "_connected._udp"
        private const val SERVICE_INSTANCE_PREFIX = "conn"

        private const val REATTACH_DELAY_MS = 5_000L
        private const val STALE_PEER_MS = 45_000L
        private const val CLEANUP_INTERVAL_MS = 5_000L
        private const val NETWORK_REQUEST_COOLDOWN_MS = 20_000L
        // Watchdog bound for NAN data-path requests: without a system-side
        // timeout, a request whose path never materializes would wedge its
        // slot forever (see cleanupStaleState eviction).
        private const val NETWORK_REQUEST_TIMEOUT_MS = 30_000L
        private const val IPPROTO_UDP = 17

        fun isSupported(context: Context): Boolean {
            if (Build.VERSION.SDK_INT < 29) return false
            val manager = context.getSystemService(Context.WIFI_AWARE_SERVICE) as? AndroidWifiAwareManager
            return manager != null
        }
    }

    private data class AwarePeer(
        val deviceId: String,
        val name: String,
        val deviceType: String,
        val port: Int,
        val peerHandle: PeerHandle,
        val handleSource: PeerHandleSource,
        val psk: String,
        val lastSeenAtMs: Long = SystemClock.elapsedRealtime(),
    )

    private enum class PeerHandleSource {
        Publish,
        Subscribe,
    }

    private val awareManager = context.getSystemService(Context.WIFI_AWARE_SERVICE) as? AndroidWifiAwareManager
    private var session: WifiAwareSession? = null
    private var publishSession: PublishDiscoverySession? = null
    private var subscribeSession: SubscribeDiscoverySession? = null
    private val handler = Handler(Looper.getMainLooper())

    private val peers = ConcurrentHashMap<String, AwarePeer>()
    private val peersByHandle = ConcurrentHashMap<PeerHandle, String>()
    private val lastPeerLogAt = ConcurrentHashMap<String, Long>()
    private val networkCallbacks = ConcurrentHashMap<String, ConnectivityManager.NetworkCallback>()
    private val networkRequestStartedAt = ConcurrentHashMap<String, Long>()
    private val connectedPeers = ConcurrentHashMap.newKeySet<String>()
    private val connectedEndpoints = ConcurrentHashMap<String, Pair<String, Int>>()

    @Volatile private var pendingPeerId: String? = null
    @Volatile private var lastAttachAttempt = 0L
    @Volatile private var attachRetryScheduled = false
    /** Guards against the un-cancellable manager.attach() completing after stop(). */
    @Volatile private var started = false
    @Volatile private var ignoredPublishTerminations = 0
    @Volatile private var ignoredSubscribeTerminations = 0

    var onAwareConnected: ((peerId: String, ipv6: String, port: Int) -> Unit)? = null
    var onAwareLost: ((peerId: String) -> Unit)? = null
    private val attachCallback = object : AttachCallback() {
        override fun onAttachFailed() {
            scheduleAttachRetry("WiFi Aware attach failed, retrying...")
        }

        override fun onAttached(wifiAwareSession: WifiAwareSession) {
            // attach() cannot be cancelled: if the system completes it after
            // stop(), blindly adopting the session resurrected publish/
            // subscribe sessions nothing would ever close.
            if (!started) {
                Log.d(TAG, "Attach completed after stop() — closing session")
                wifiAwareSession.close()
                return
            }
            Log.d(TAG, "WiFi Aware attached")
            attachRetryScheduled = false
            session = wifiAwareSession
            startPublishSubscribe()
        }
    }

    private val publishCallback = object : DiscoverySessionCallback() {
        override fun onPublishStarted(session: PublishDiscoverySession) {
            Log.d(TAG, "WiFi Aware publish started")
            clearPeersForSource(PeerHandleSource.Publish)
            publishSession = session
        }

        override fun onSessionConfigFailed() {
            Log.w(TAG, "WiFi Aware publish config failed")
            refreshPublish()
        }

        override fun onSessionTerminated() {
            Log.w(TAG, "WiFi Aware publish session terminated; refreshing")
            clearPeersForSource(PeerHandleSource.Publish)
            publishSession = null
            if (ignoredPublishTerminations > 0) {
                ignoredPublishTerminations -= 1
                return
            }
            refreshPublish()
        }

        override fun onMessageReceived(peerHandle: PeerHandle, message: ByteArray) {
            handlePeerMessage(peerHandle, message, PeerHandleSource.Publish)
        }
    }

    private val subscribeCallback = object : DiscoverySessionCallback() {
        override fun onSubscribeStarted(session: SubscribeDiscoverySession) {
            Log.d(TAG, "WiFi Aware subscribe started")
            clearPeersForSource(PeerHandleSource.Subscribe)
            subscribeSession = session
        }

        override fun onSessionConfigFailed() {
            Log.w(TAG, "WiFi Aware subscribe config failed")
            refreshSubscribe()
        }

        override fun onSessionTerminated() {
            Log.w(TAG, "WiFi Aware subscribe session terminated; refreshing")
            clearPeersForSource(PeerHandleSource.Subscribe)
            subscribeSession = null
            if (ignoredSubscribeTerminations > 0) {
                ignoredSubscribeTerminations -= 1
                return
            }
            refreshSubscribe()
        }

        override fun onServiceDiscovered(
            peerHandle: PeerHandle,
            serviceSpecificInfo: ByteArray,
            matchFilter: List<ByteArray>
        ) {
            Log.d(TAG, "WiFi Aware service discovered")
            handleServiceDiscovered(peerHandle, serviceSpecificInfo)
        }

        override fun onServiceLost(peerHandle: PeerHandle, reason: Int) {
            val deviceId = peersByHandle.remove(peerHandle)
            if (deviceId != null) {
                val peer = peers[deviceId]
                if (peer?.peerHandle == peerHandle) {
                    peers.remove(deviceId)
                }
                Log.d(TAG, "WiFi Aware service lost: $deviceId (reason: $reason)")
            }
        }

        override fun onMessageReceived(peerHandle: PeerHandle, message: ByteArray) {
            handlePeerMessage(peerHandle, message, PeerHandleSource.Subscribe)
        }
    }

    @RequiresPermission(
        anyOf = [
            Manifest.permission.ACCESS_FINE_LOCATION,
            Manifest.permission.NEARBY_WIFI_DEVICES,
        ],
    )
    fun start() {
        started = true
        attach()
        startCleanupLoop()
    }

    fun stop() {
        started = false
        handler.removeCallbacksAndMessages(null)
        publishSession?.close()
        subscribeSession?.close()
        session?.close()
        unregisterAwareNetworks()
        publishSession = null
        subscribeSession = null
        session = null
        peers.clear()
        peersByHandle.clear()
        lastPeerLogAt.clear()
        networkRequestStartedAt.clear()
        connectedPeers.clear()
        connectedEndpoints.clear()
        attachRetryScheduled = false
        ignoredPublishTerminations = 0
        ignoredSubscribeTerminations = 0
        pendingPeerId = null
        Log.d(TAG, "WiFi Aware manager stopped")
    }

    @RequiresPermission(
        anyOf = [
            Manifest.permission.ACCESS_FINE_LOCATION,
            Manifest.permission.NEARBY_WIFI_DEVICES,
        ],
    )
    fun requestConnect(deviceId: String) {
        val peer = peers[deviceId]
        Log.d(TAG, "WiFi Aware connect requested for ${peer?.name ?: deviceId} ($deviceId)")

        pendingPeerId = deviceId

        if (peer == null) {
            Log.d(TAG, "No WiFi Aware peer for $deviceId yet; waiting for discovery")
            refreshPublish()
            refreshSubscribe()
            return
        }

        connectedEndpoints[deviceId]?.let { (ip, port) ->
            Log.d(TAG, "WiFi Aware endpoint already connected for $deviceId")
            handler.post {
                onAwareConnected?.invoke(deviceId, ip, port)
            }
            return
        }

        if (!isUsableForNetworkRequest(peer)) {
            Log.d(TAG, "Waiting for ${requestRoleName(peer)} session peer handle for $deviceId")
            refreshPublish()
            refreshSubscribe()
            return
        }

        maybeRequestAwareNetwork(peer)
    }

    fun isConnected(deviceId: String): Boolean = connectedEndpoints.containsKey(deviceId)

    fun connectedEndpoint(deviceId: String): Pair<String, Int>? = connectedEndpoints[deviceId]

    private fun clearPeersForSource(source: PeerHandleSource) {
        val stalePeers = peers.values.filter { it.handleSource == source }
        stalePeers.forEach { peer ->
            peers.remove(peer.deviceId, peer)
            peersByHandle.remove(peer.peerHandle)
        }
    }

    @SuppressLint("MissingPermission")
    private fun attach() {
        val manager = awareManager ?: run {
            Log.w(TAG, "WiFi Aware manager unavailable")
            return
        }
        if (!manager.isAvailable) {
            scheduleAttachRetry("WiFi Aware currently unavailable, retrying...")
            return
        }

        val now = SystemClock.elapsedRealtime()
        if (now - lastAttachAttempt < REATTACH_DELAY_MS) {
            scheduleAttachRetry("WiFi Aware attach throttled, retrying...")
            return
        }
        lastAttachAttempt = now

        session?.close()
        session = null
        try {
            manager.attach(attachCallback, handler)
        } catch (e: SecurityException) {
            Log.w(TAG, "WiFi Aware attach blocked by permission or Location state", e)
            scheduleAttachRetry("WiFi Aware attach blocked, retrying...")
        }
    }

    private fun scheduleAttachRetry(message: String) {
        if (attachRetryScheduled) return
        attachRetryScheduled = true
        Log.w(TAG, message)
        handler.postDelayed({
            attachRetryScheduled = false
            attach()
        }, REATTACH_DELAY_MS)
    }

    @SuppressLint("MissingPermission")
    private fun startPublishSubscribe() {
        val s = session ?: return
        refreshPublish()
        refreshSubscribe()
    }

    @SuppressLint("MissingPermission")
    private fun refreshPublish() {
        val s = session ?: return
        publishSession?.let {
            ignoredPublishTerminations += 1
            it.close()
            publishSession = null
        }

        val local = try {
            getLocalDevice()
        } catch (e: Exception) {
            Log.w(TAG, "Failed to get local device", e)
            return
        }

        val matchName = local.name

        val serviceInfo = buildServiceInfo(local.id, matchName, local.deviceType.name.lowercase(), local.port.toInt())
        val config = PublishConfig.Builder()
            .setServiceName(SERVICE_TYPE)
            .setPublishType(PublishConfig.PUBLISH_TYPE_SOLICITED)
            .setServiceSpecificInfo(serviceInfo)
            .build()

        try {
            s.publish(config, publishCallback, handler)
        } catch (e: SecurityException) {
            Log.w(TAG, "WiFi Aware publish blocked by permission or Location state", e)
        } catch (e: IllegalArgumentException) {
            // The framework rejects invalid configs (e.g. oversized service
            // info) with IllegalArgumentException; never crash the attach
            // callback over one — buildServiceInfo already caps the payload.
            Log.w(TAG, "WiFi Aware publish rejected: ${e.message}")
        }
    }

    @SuppressLint("MissingPermission")
    private fun refreshSubscribe() {
        val s = session ?: return
        subscribeSession?.let {
            ignoredSubscribeTerminations += 1
            it.close()
            subscribeSession = null
        }

        val config = SubscribeConfig.Builder()
            .setServiceName(SERVICE_TYPE)
            .setSubscribeType(SubscribeConfig.SUBSCRIBE_TYPE_ACTIVE)
            .build()

        try {
            s.subscribe(config, subscribeCallback, handler)
        } catch (e: SecurityException) {
            Log.w(TAG, "WiFi Aware subscribe blocked by permission or Location state", e)
        } catch (e: IllegalArgumentException) {
            Log.w(TAG, "WiFi Aware subscribe rejected: ${e.message}")
        }
    }

    private fun buildServiceInfo(
        deviceId: String,
        name: String,
        deviceType: String,
        port: Int,
    ): ByteArray {
        // The framework rejects publish/subscribe configs whose payload
        // exceeds the driver's maximum service-specific info length (255
        // bytes on most devices) with an IllegalArgumentException. Fit the
        // payload up front instead of crashing the attach callback.
        val maxBytes = awareManager?.characteristics?.maxServiceSpecificInfoLength ?: 0
        return encodeTxtRecords(
            fitServiceInfoEntries(deviceId, name, deviceType, port, maxBytes)
        )
    }

    private fun decodeTxtRecords(data: ByteArray): Map<String, String> {
        val entries = mutableMapOf<String, String>()
        var offset = 0
        while (offset < data.size) {
            val len = data[offset].toInt() and 0xFF
            offset++
            if (offset + len > data.size) break
            val kvBytes = data.copyOfRange(offset, offset + len)
            offset += len
            val kv = String(kvBytes, StandardCharsets.UTF_8)
            val eqIdx = kv.indexOf('=')
            if (eqIdx > 0) {
                entries[kv.substring(0, eqIdx)] = kv.substring(eqIdx + 1)
            }
        }
        return entries
    }

    private fun handleServiceDiscovered(peerHandle: PeerHandle, serviceSpecificInfo: ByteArray) {
        val entries = decodeTxtRecords(serviceSpecificInfo)
        val peer = processDiscoveredPeer(peerHandle, PeerHandleSource.Subscribe, entries) ?: return
        if (shouldInitiate(peer.deviceId)) {
            sendLocalInfo(peerHandle)
            requestAwareNetworkSoon(peer.deviceId)
        }
    }

    private fun handlePeerMessage(peerHandle: PeerHandle, message: ByteArray, source: PeerHandleSource) {
        val entries = decodeTxtRecords(message)
        val peer = processDiscoveredPeer(peerHandle, source, entries) ?: return
        maybeRequestAwareNetwork(peer)
    }

    private fun processDiscoveredPeer(
        peerHandle: PeerHandle,
        source: PeerHandleSource,
        entries: Map<String, String>,
    ): AwarePeer? {
        val localId = try {
            getLocalDevice().id
        } catch (_: Exception) {
            return null
        }

        val deviceId = entries[MSG_KEY_DEVICE_ID]?.trim().orEmpty()
        if (deviceId.isEmpty() || deviceId == localId) return null

        val protocolVersion = entries[MSG_KEY_VERSION]?.toIntOrNull() ?: 1
        if (protocolVersion < MIN_COMPATIBLE_VERSION) return null

        val port = entries[MSG_KEY_PORT]?.toIntOrNull() ?: return null
        if (port !in 1..65535) return null

        val name = entries[MSG_KEY_NAME]?.trim()?.ifBlank { null } ?: "Unknown"
        val deviceType = entries[MSG_KEY_TYPE]?.trim()?.ifBlank { null } ?: "unknown"
        val psk = generatePairPsk(localId, deviceId)

        val now = SystemClock.elapsedRealtime()
        val existing = peers[deviceId]
        val keepExistingHandle =
            existing != null &&
                isUsableForNetworkRequest(existing) &&
                !isUsableForNetworkRequest(deviceId, source)
        val peer = if (keepExistingHandle) {
            existing.copy(
                name = name,
                deviceType = deviceType,
                port = port,
                psk = psk,
                lastSeenAtMs = now,
            )
        } else {
            AwarePeer(
                deviceId = deviceId,
                name = name,
                deviceType = deviceType,
                port = port,
                peerHandle = peerHandle,
                handleSource = source,
                psk = psk,
                lastSeenAtMs = now,
            )
        }

        peers[deviceId] = peer
        peersByHandle[peerHandle] = deviceId

        val lastLog = lastPeerLogAt[deviceId] ?: 0L
        if (now - lastLog > 2_000L) {
            Log.d(TAG, "WiFi Aware peer: $name ($deviceId)")
            lastPeerLogAt[deviceId] = now
        }

        injectPeer(peer)
        return peer
    }

    private fun injectPeer(peer: AwarePeer) {
        try {
            injectProximityDevice(
                peer.deviceId,
                peer.name,
                peer.deviceType,
                "0.0.0.0",
                peer.port.toUShort(),
            )
        } catch (e: Exception) {
            Log.w(TAG, "Failed to inject proximity device", e)
        }
    }

    @SuppressLint("MissingPermission")
    private fun maybeRequestAwareNetwork(peer: AwarePeer) {
        val isPublisher = !shouldInitiate(peer.deviceId)
        if (!isUsableForNetworkRequest(peer)) {
            Log.d(TAG, "Waiting for ${requestRoleName(peer)} session peer handle for ${peer.deviceId}")
            return
        }
        requestAwareNetwork(peer, isPublisher)
    }

    private fun isUsableForNetworkRequest(peer: AwarePeer): Boolean =
        isUsableForNetworkRequest(peer.deviceId, peer.handleSource)

    private fun isUsableForNetworkRequest(deviceId: String, source: PeerHandleSource): Boolean {
        val isPublisher = !shouldInitiate(deviceId)
        return if (isPublisher) {
            source == PeerHandleSource.Publish
        } else {
            source == PeerHandleSource.Subscribe
        }
    }

    private fun requestRoleName(peer: AwarePeer): String =
        if (!shouldInitiate(peer.deviceId)) "publish" else "subscribe"

    private fun requestAwareNetworkSoon(deviceId: String) {
        handler.postDelayed({
            val peer = peers[deviceId] ?: return@postDelayed
            maybeRequestAwareNetwork(peer)
        }, 1_500L)
    }

    @SuppressLint("MissingPermission")
    private fun requestAwareNetwork(peer: AwarePeer, isPublisher: Boolean) {
        if (connectedPeers.contains(peer.deviceId)) {
            Log.d(TAG, "WiFi Aware network already connected for ${peer.deviceId}")
            return
        }
        val key = "${peer.deviceId}:${if (isPublisher) "pub" else "sub"}"
        if (networkCallbacks.containsKey(key)) {
            Log.d(TAG, "WiFi Aware network request already active for ${peer.deviceId} ($key)")
            return
        }
        val now = SystemClock.elapsedRealtime()
        val lastStartedAt = networkRequestStartedAt[key] ?: 0L
        if (now - lastStartedAt < NETWORK_REQUEST_COOLDOWN_MS) {
            Log.d(TAG, "WiFi Aware network request cooldown active for ${peer.deviceId}")
            return
        }

        val discoverySession: DiscoverySession = if (isPublisher) {
            publishSession ?: run {
                Log.d(TAG, "WiFi Aware publish session not ready for ${peer.deviceId}")
                return
            }
        } else {
            subscribeSession ?: run {
                Log.d(TAG, "WiFi Aware subscribe session not ready for ${peer.deviceId}")
                return
            }
        }

        val specifier = buildNetworkSpecifier(discoverySession, peer, isPublisher)

        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI_AWARE)
            .setNetworkSpecifier(specifier)
            .build()

        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                Log.d(TAG, "WiFi Aware network available for ${peer.deviceId}")
            }

            override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
                val info = capabilities.transportInfo as? WifiAwareNetworkInfo ?: return
                handleAwareNetworkReady(network, info, peer)
            }

            override fun onLost(network: Network) {
                Log.d(TAG, "WiFi Aware network lost for ${peer.deviceId}")
                networkCallbacks.remove(key)
                networkRequestStartedAt.remove(key)
                connectedPeers.remove(peer.deviceId)
                connectedEndpoints.remove(peer.deviceId)
                handler.post { onAwareLost?.invoke(peer.deviceId) }
            }

            override fun onUnavailable() {
                Log.d(TAG, "WiFi Aware network unavailable for ${peer.deviceId}")
                networkCallbacks.remove(key)
                networkRequestStartedAt.remove(key)
                connectedPeers.remove(peer.deviceId)
                connectedEndpoints.remove(peer.deviceId)
                handler.post { onAwareLost?.invoke(peer.deviceId) }
            }
        }

        networkCallbacks[key] = callback
        networkRequestStartedAt[key] = now
        try {
            Log.d(
                TAG,
                "Requesting WiFi Aware network for ${peer.deviceId} as ${if (isPublisher) "publisher" else "subscriber"}",
            )
            cm.requestNetwork(request, callback, handler)
            Log.d(TAG, "WiFi Aware network request submitted for ${peer.deviceId} ($key)")
        } catch (e: Exception) {
            networkCallbacks.remove(key)
            networkRequestStartedAt.remove(key)
            Log.w(TAG, "WiFi Aware network request failed: ${e.message}", e)
        }
    }

    private fun buildNetworkSpecifier(
        discoverySession: DiscoverySession,
        peer: AwarePeer,
        isPublisher: Boolean,
    ): NetworkSpecifier {
        val builder = WifiAwareNetworkSpecifier.Builder(discoverySession, peer.peerHandle)
            .setPskPassphrase(peer.psk)
        if (isPublisher) {
            val localPort = getLocalDevice().port.toInt()
            builder.setPort(localPort)
            builder.setTransportProtocol(IPPROTO_UDP)
        }
        return builder.build()
    }

    private fun handleAwareNetworkReady(network: Network, info: WifiAwareNetworkInfo, peer: AwarePeer) {
        if (!connectedPeers.add(peer.deviceId)) return

        val peerAddress = info.peerIpv6Addr
        val peerIpv6 = peerAddress?.hostAddress?.substringBefore('%')
        val peerScopeId = peerAddress?.scopeId ?: 0
        val peerPort = info.port.takeIf { it > 0 } ?: peer.port
        if (peerIpv6 == null) {
            Log.w(TAG, "WiFi Aware network ready but missing peer IPv6 for ${peer.deviceId}")
            connectedPeers.remove(peer.deviceId)
            return
        }

        try {
            val localPort = getLocalDevice().port.toInt()
            val socket = DatagramSocket(null).apply {
                reuseAddress = true
                bind(InetSocketAddress(localPort))
            }
            try {
                network.bindSocket(socket)
                val boundPort = socket.localPort
                val pfd = ParcelFileDescriptor.fromDatagramSocket(socket)
                val fdNum = pfd.detachFd()
                // Ownership contract (see ffi injectAwareSocket): Rust dup(2)s
                // the descriptor and never closes the caller's fd — the raw fd
                // stays ours. Closing `socket` releases exactly our handle; the
                // Rust-owned duplicate keeps the UDP socket alive. Without this,
                // every reconnect cycle leaks a Java-side handle bound to the
                // same SO_REUSEADDR port, making unicast delivery ambiguous.
                socket.close()
                injectAwareSocket(fdNum, peerIpv6, peerScopeId, peerPort.toUShort())
                connectedEndpoints[peer.deviceId] = Pair(peerIpv6, peerPort)
                // Publish the real NAN address to the core. Discovery for this
                // peer currently carries the 0.0.0.0 placeholder; without this
                // update, sends queued for an already-trusted offline device
                // never learn a dialable address and expire still queued.
                runCatching {
                    injectProximityDevice(
                        peer.deviceId,
                        peer.name,
                        peer.deviceType,
                        peerIpv6,
                        peerPort.toUShort(),
                    )
                }.onFailure {
                    Log.w(TAG, "Failed to inject WiFi Aware peer endpoint", it)
                }
                Log.d(
                    TAG,
                    "Injected WiFi Aware socket for ${peer.deviceId}: localPort=$boundPort, peer=[$peerIpv6%$peerScopeId]:$peerPort",
                )
            } catch (e: Exception) {
                // Error before/after injection: release OUR handle so failed
                // binds don't leak descriptors. (Idempotent — close() twice is
                // a no-op, covering the post-close inject-failure path.)
                runCatching { socket.close() }.onFailure {
                    Log.w(TAG, "Failed to close aware socket during error cleanup", it)
                }
                throw e
            }
        } catch (e: Exception) {
            Log.w(TAG, "Failed to bind/inject WiFi Aware socket: ${e.message}", e)
            connectedPeers.remove(peer.deviceId)
            return
        }

        handler.post {
            onAwareConnected?.invoke(peer.deviceId, peerIpv6, peerPort)
        }
    }

    private fun unregisterAwareNetworks() {
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        networkCallbacks.values.forEach { callback ->
            runCatching { cm.unregisterNetworkCallback(callback) }.onFailure {
                Log.w(TAG, "Failed to unregister aware network callback", it)
            }
        }
        networkCallbacks.clear()
        networkRequestStartedAt.clear()
        connectedPeers.clear()
        connectedEndpoints.clear()
    }

    private fun sendLocalInfo(peerHandle: PeerHandle) {
        val sub = subscribeSession ?: return
        val local = try {
            getLocalDevice()
        } catch (e: Exception) {
            Log.w(TAG, "Failed to get local device for WiFi Aware message", e)
            return
        }
        val info = buildServiceInfo(local.id, local.name, local.deviceType.name.lowercase(), local.port.toInt())
        runCatching { sub.sendMessage(peerHandle, 0, info) }
            .onFailure { Log.w(TAG, "Failed to send WiFi Aware peer info: ${it.message}") }
    }

    /**
     * SECURITY NOTE: This PSK is derived deterministically from the two device
     * IDs, which are broadcast in cleartext NAN service info, using a key
     * embedded in the app binary. Any party running this app can therefore
     * derive the same passphrase for any pair of discovered devices — the
     * Aware-layer passphrase provides NO authentication against a determined
     * attacker. Actual content protection rests on the QUIC/TLS layer above
     * (certificate fingerprint pinning), which remains sound.
     *
     * A proper fix requires exchanging a per-pair random secret during the
     * user-approved pairing handshake, persisting it in the keystore, and
     * deriving the PSK from it for subsequent sessions — a cross-version
     * protocol change that must coordinate both endpoints (and gracefully
     * fall back for mixed fleets / first contact).
     */
    private fun generatePairPsk(localId: String, peerId: String): String {
        val ids = listOf(localId, peerId).sorted().joinToString(":")
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec("connected-aware-pair-psk".toByteArray(), "HmacSHA256"))
        val hash = mac.doFinal(ids.toByteArray(StandardCharsets.UTF_8))
        return Base64.getEncoder().encodeToString(hash.copyOf(24))
    }

    private fun shouldInitiate(peerId: String): Boolean {
        val localId = try {
            getLocalDevice().id
        } catch (_: Exception) {
            return true
        }
        return localId > peerId
    }

    private val cleanupRunnable = object : Runnable {
        override fun run() {
            cleanupStaleState()
            handler.postDelayed(this, CLEANUP_INTERVAL_MS)
        }
    }

    private fun startCleanupLoop() {
        handler.removeCallbacks(cleanupRunnable)
        handler.postDelayed(cleanupRunnable, CLEANUP_INTERVAL_MS)
    }

    private fun cleanupStaleState() {
        val now = SystemClock.elapsedRealtime()
        val staleIds = mutableListOf<String>()

        for ((id, peer) in peers) {
            if (now - peer.lastSeenAtMs > STALE_PEER_MS) {
                staleIds.add(id)
            }
        }

        for (id in staleIds) {
            val peer = peers.remove(id)
            if (peer != null) {
                peersByHandle.remove(peer.peerHandle)
            }
            lastPeerLogAt.remove(id)
            evictNetworkRequestsFor(id, notifyLost = false)
            if (pendingPeerId == id) pendingPeerId = null
        }

        // Watchdog: a NAN data-path request that never completes produces NO
        // system callback (onUnavailable only fires for the timeout overloads
        // we do not use). Without this eviction a single flaky peer wedges its
        // connect slot forever — every retry short-circuits on the stale entry.
        val expiredKeys = networkCallbacks.keys.filter { key ->
            val startedAt = networkRequestStartedAt[key] ?: return@filter false
            now - startedAt > NETWORK_REQUEST_TIMEOUT_MS
        }
        for (key in expiredKeys) {
            val deviceId = key.substringBefore(':')
            Log.w(TAG, "WiFi Aware network request timed out for $key — evicting")
            evictNetworkRequest(key, deviceId, notifyLost = true)
        }
    }

    /** Unregister + forget every in-flight network request for [deviceId]. */
    private fun evictNetworkRequestsFor(deviceId: String, notifyLost: Boolean) {
        val keys = networkCallbacks.keys.filter { it.startsWith("$deviceId:") }
        for (key in keys) {
            evictNetworkRequest(key, deviceId, notifyLost)
        }
    }

    private fun evictNetworkRequest(key: String, deviceId: String, notifyLost: Boolean) {
        val callback = networkCallbacks.remove(key) ?: return
        networkRequestStartedAt.remove(key)
        try {
            val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            cm.unregisterNetworkCallback(callback)
        } catch (_: Exception) {
            // Already unregistered by the system (onLost/onUnavailable path)
        }
        connectedPeers.remove(deviceId)
        connectedEndpoints.remove(deviceId)
        if (notifyLost) {
            handler.post { onAwareLost?.invoke(deviceId) }
        }
    }
}

// ---------------------------------------------------------------------------
// Wi-Fi Aware service-info codec
//
// Pure, framework-free helpers for the NAN service-specific info payload: a
// sequence of length-prefixed UTF-8 "key=value" entries. Extracted from
// ConnectedWifiAwareManager so they are unit testable on the JVM
// (see ServiceInfoTest).
// ---------------------------------------------------------------------------

private const val PROTOCOL_VERSION = 1
private const val MIN_COMPATIBLE_VERSION = 1
private const val MSG_KEY_DEVICE_ID = "id"
private const val MSG_KEY_NAME = "name"
private const val MSG_KEY_TYPE = "type"
private const val MSG_KEY_PORT = "port"
private const val MSG_KEY_VERSION = "ver"
private const val MSG_KEY_PAIRING_NAME = "pairingName"
private const val MSG_KEY_VENDOR_NAME = "vendorName"
private const val MSG_KEY_MODEL_NAME = "modelName"

/** Fallback used when the driver does not report its maximum payload size. */
private const val DEFAULT_MAX_SERVICE_INFO_BYTES = 255
private const val SERVICE_INFO_NAME_BUDGET_BYTES = 48
private const val SERVICE_INFO_NAME_BUDGET_STEP_BYTES = 8

/**
 * Truncates [value] to at most [maxBytes] UTF-8 bytes without splitting a
 * multi-byte character.
 */
internal fun truncateUtf8(value: String, maxBytes: Int): String {
    if (maxBytes <= 0) return ""
    val bytes = value.toByteArray(StandardCharsets.UTF_8)
    if (bytes.size <= maxBytes) return value
    var end = maxBytes
    // Continuation bytes are 10xxxxxx; back off to a character boundary.
    while (end > 0 && (bytes[end].toInt() and 0xC0) == 0x80) {
        end--
    }
    return String(bytes, 0, end, StandardCharsets.UTF_8)
}

/** Encodes the length-prefixed "key=value" payload sent via NAN discovery. */
internal fun encodeTxtRecords(entries: Map<String, String>): ByteArray {
    val buffer = ByteBuffer.allocate(1024)
    for ((key, value) in entries) {
        val kvBytes = "$key=$value".toByteArray(StandardCharsets.UTF_8)
        buffer.put((kvBytes.size and 0xFF).toByte())
        buffer.put(kvBytes)
    }
    buffer.flip()
    val result = ByteArray(buffer.remaining())
    buffer.get(result)
    return result
}

/**
 * Builds a service-info entry map that fits within [maxBytes], shrinking the
 * free-form name fields by UTF-8 bytes and, as a last resort, dropping the
 * optional descriptive fields. A non-positive [maxBytes] means the driver
 * did not report a limit and the default is used.
 */
internal fun fitServiceInfoEntries(
    deviceId: String,
    name: String,
    deviceType: String,
    port: Int,
    maxBytes: Int,
): Map<String, String> {
    val limit = if (maxBytes > 0) maxBytes else DEFAULT_MAX_SERVICE_INFO_BYTES
    var nameBudget = SERVICE_INFO_NAME_BUDGET_BYTES
    var entries = serviceInfoEntries(deviceId, name, deviceType, port, nameBudget)
    while (encodeTxtRecords(entries).size > limit && nameBudget > 0) {
        nameBudget = maxOf(0, nameBudget - SERVICE_INFO_NAME_BUDGET_STEP_BYTES)
        entries = serviceInfoEntries(deviceId, name, deviceType, port, nameBudget)
    }
    if (encodeTxtRecords(entries).size > limit) {
        // Drivers reporting unusually small limits still get the identity
        // fields; the descriptive extras are droppable.
        entries = entries.filterKeys { key ->
            key != MSG_KEY_VENDOR_NAME && key != MSG_KEY_MODEL_NAME
        }
    }
    return entries
}

private fun serviceInfoEntries(
    deviceId: String,
    name: String,
    deviceType: String,
    port: Int,
    nameBudgetBytes: Int,
): Map<String, String> {
    val displayName = truncateUtf8(name, nameBudgetBytes)
    return linkedMapOf(
        MSG_KEY_DEVICE_ID to deviceId,
        MSG_KEY_NAME to displayName,
        MSG_KEY_TYPE to truncateUtf8(deviceType, SERVICE_INFO_NAME_BUDGET_BYTES),
        MSG_KEY_PORT to port.toString(),
        MSG_KEY_VERSION to PROTOCOL_VERSION.toString(),
        MSG_KEY_PAIRING_NAME to displayName,
        MSG_KEY_VENDOR_NAME to "Connected",
        MSG_KEY_MODEL_NAME to truncateUtf8(deviceType, SERVICE_INFO_NAME_BUDGET_BYTES),
    )
}
