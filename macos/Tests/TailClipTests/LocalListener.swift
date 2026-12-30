import Network

extension NWListener {
    /// On 127.0.0.1 only, like the devices in the tests. One on every address can be given the port
    /// that a device already has there, or the other way round, and the device then takes its calls.
    static func local() throws -> NWListener {
        let p = NWParameters.tcp
        p.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        return try NWListener(using: p)
    }
}
