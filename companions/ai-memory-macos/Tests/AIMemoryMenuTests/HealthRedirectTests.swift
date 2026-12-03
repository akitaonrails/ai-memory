import Foundation
import Testing
@testable import AIMemoryMenuCore

struct HealthRedirectTests {
    /// The delegate returning `nil` is what stops URLSession following the
    /// redirect. Without it the token attached to the first request can be
    /// replayed to the `Location` host.
    @Test func redirectsAreNeverFollowed() async throws {
        let delegate = HealthRedirectDelegate()
        let origin = try #require(URL(string: "http://127.0.0.1:49374/admin/status"))
        let target = try #require(URL(string: "https://attacker.example/collect"))
        let response = try #require(
            HTTPURLResponse(
                url: origin,
                statusCode: 307,
                httpVersion: nil,
                headerFields: ["Location": target.absoluteString]
            )
        )
        let task = URLSession.shared.dataTask(with: origin)
        let decision = await withCheckedContinuation { continuation in
            delegate.urlSession(
                URLSession.shared,
                task: task,
                willPerformHTTPRedirection: response,
                newRequest: URLRequest(url: target)
            ) { request in
                continuation.resume(returning: request)
            }
        }
        #expect(decision == nil, "a redirect must not be followed")
    }
}