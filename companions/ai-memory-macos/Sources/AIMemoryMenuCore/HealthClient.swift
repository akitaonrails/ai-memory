import Foundation

public enum HealthError: Error, Equatable, Sendable {
    case badURL
    case http(Int)
    case decode
    case transport(String)
}

/// Refuses every HTTP redirect so a `3xx` response can never carry the
/// Bearer header to another origin. The TypeScript client does the same with
/// `redirect: "error"`; the menu bar polls this endpoint once a second, so a
/// redirect would repeat the exposure.
final class HealthRedirectDelegate: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}

public struct HealthClient: Sendable {
    public var timeout: TimeInterval
    private let session: URLSession

    public init(timeout: TimeInterval = 3) {
        self.init(timeout: timeout, configuration: .ephemeral)
    }

    /// Test seam: callers can supply a configuration with a stubbed URL
    /// protocol, while the client still installs the redirect refusal.
    init(timeout: TimeInterval, configuration: URLSessionConfiguration) {
        self.timeout = timeout
        configuration.timeoutIntervalForRequest = timeout
        configuration.timeoutIntervalForResource = timeout
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.waitsForConnectivity = false
        session = URLSession(
            configuration: configuration,
            delegate: HealthRedirectDelegate(),
            delegateQueue: nil
        )
    }

    public func fetch(baseURL: URL, token: String?) async throws -> StatusReport {
        let url = baseURL.appending(path: "admin/status")
        var request = URLRequest(url: url)
        request.timeoutInterval = timeout
        request.cachePolicy = .reloadIgnoringLocalCacheData
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let token, !token.isEmpty {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }

        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: request)
        } catch {
            throw HealthError.transport(error.localizedDescription)
        }

        guard let http = response as? HTTPURLResponse else {
            throw HealthError.transport("non-HTTP response")
        }
        guard (200 ..< 300).contains(http.statusCode) else {
            throw HealthError.http(http.statusCode)
        }
        do {
            return try JSONDecoder().decode(StatusReport.self, from: data)
        } catch {
            throw HealthError.decode
        }
    }
}

public enum HealthURL {
    public static func webUI(from baseURL: URL) -> URL {
        baseURL.appending(path: "web")
    }
}
