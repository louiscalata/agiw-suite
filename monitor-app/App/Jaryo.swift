import SwiftUI

enum Jaryo {
    enum Role: CGFloat {
        case ui = 13, body = 14, name = 16, title = 20, display = 28
    }

    static func font(_ role: Role, scale: CGFloat, figures: Bool = false) -> Font {
        let weight: Font.Weight = role.rawValue >= Role.name.rawValue ? .semibold : .regular
        return .system(size: role.rawValue * scale, weight: weight, design: figures ? .monospaced : .default)
    }

    static let copper = Color(red: 196 / 255, green: 122 / 255, blue: 58 / 255)
    static let gap: CGFloat = 8
    static let inset: CGFloat = 16
    static let section: CGFloat = 24

    static func scheme(_ theme: Theme?) -> ColorScheme? {
        switch theme {
        case .dark: return .dark
        case .light: return .light
        case .system, nil: return nil
        }
    }
}

private struct TextScale: EnvironmentKey {
    static let defaultValue: CGFloat = 1
}

extension EnvironmentValues {
    var textScale: CGFloat {
        get { self[TextScale.self] }
        set { self[TextScale.self] = newValue }
    }
}

struct PrimaryAction: ButtonStyle {
    @Environment(\.isEnabled) private var enabled
    @Environment(\.isFocused) private var focused

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .fontWeight(.semibold)
            .padding(.horizontal, Jaryo.inset)
            .frame(minHeight: 44)
            .foregroundStyle(enabled ? Color.black : Color.primary)
            .background(enabled ? Jaryo.copper : Color.clear)
            .overlay(Rectangle().stroke(Color.primary, lineWidth: configuration.isPressed ? 3 : 1))
            .overlay(Rectangle().inset(by: -4).stroke(focused ? Jaryo.copper : Color.clear, lineWidth: 3))
    }
}

struct Surface<Content: View>: View {
    @ObservedObject var preferences: Preferences
    @Environment(\.colorScheme) private var scheme
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: Jaryo.gap) {
            if let theme = preferences.theme, let size = preferences.textSize {
                content()
                    .environment(\.textScale, size.scale)
                    .font(Jaryo.font(.body, scale: size.scale))
                    .background((Jaryo.scheme(theme) ?? scheme) == .dark ? Color.black : Color.white)
            } else {
                StatusLabel(title: "Invalid display preferences", detail: "Choose a theme and text size to continue.")
                PreferenceFields(preferences: preferences)
                Button("Quit") { NSApp.terminate(nil) }
            }
        }
        .preferredColorScheme(Jaryo.scheme(preferences.theme))
    }
}

struct PreferenceFields: View {
    @ObservedObject var preferences: Preferences

    var body: some View {
        Form {
            Picker("Theme", selection: Binding(get: { preferences.theme }, set: { choice in
                if let choice { preferences.select(choice) }
            })) {
                if preferences.theme == nil { Text("Choose a theme").tag(Theme?.none) }
                ForEach(Theme.allCases, id: \.self) { Text($0.rawValue.capitalized).tag(Optional($0)) }
            }
            Picker("Text size", selection: Binding(get: { preferences.textSize }, set: { choice in
                if let choice { preferences.select(choice) }
            })) {
                if preferences.textSize == nil { Text("Choose a size").tag(TextSize?.none) }
                ForEach(TextSize.allCases, id: \.self) { Text("\($0.rawValue)%").tag(Optional($0)) }
            }
        }
        .padding(Jaryo.inset)
    }
}
