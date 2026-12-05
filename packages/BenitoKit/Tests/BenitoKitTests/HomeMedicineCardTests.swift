import Foundation
import Testing
import BenitoKit

struct HomeMedicineCardTests {
    private let now = Date(timeIntervalSince1970: 1_790_000_000)

    @Test func hiddenWhenNoDose() {
        #expect(!HomeMedicineCard.isVisible(lastDoseAt: nil, now: now))
    }

    @Test func visibleAt23h59m() {
        let lastDose = now.addingTimeInterval(-(23 * 3600 + 59 * 60))
        #expect(HomeMedicineCard.isVisible(lastDoseAt: lastDose, now: now))
    }

    @Test func hiddenAtExactly24h() {
        let lastDose = now.addingTimeInterval(-24 * 3600)
        #expect(!HomeMedicineCard.isVisible(lastDoseAt: lastDose, now: now))
    }

    @Test(arguments: [86_401.0, 112_140.0])
    func hiddenAfter24h(age: TimeInterval) {
        let lastDose = now.addingTimeInterval(-age)
        #expect(!HomeMedicineCard.isVisible(lastDoseAt: lastDose, now: now))
    }

    @Test func reappearsWhenANewerDoseIsLogged() {
        let oldDose = now.addingTimeInterval(-(31 * 3600 + 9 * 60))
        #expect(!HomeMedicineCard.isVisible(lastDoseAt: oldDose, now: now))
        #expect(HomeMedicineCard.isVisible(lastDoseAt: now, now: now))
    }
}
