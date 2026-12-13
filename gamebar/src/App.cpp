// DualSound Xbox Game Bar widget.
//
// A UWP app whose UI is built in code (no XAML markup, so it builds with the plain C++
// build tools). Game Bar activates it through the "microsoft.gameBarUIExtension" app
// extension; it then talks to the running DualSense Audio app over its local API
// (http://127.0.0.1:47921, see src/api.rs) and can start the app through the
// "dualsound:" link when it is not running.

#include <winrt/Windows.ApplicationModel.Activation.h>
#include <winrt/Windows.Data.Json.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.System.h>
#include <winrt/Windows.UI.h>
#include <winrt/Windows.UI.Core.h>
#include <winrt/Windows.UI.Text.h>
#include <winrt/Windows.UI.Xaml.h>
#include <winrt/Windows.UI.Xaml.Controls.h>
#include <winrt/Windows.UI.Xaml.Controls.Primitives.h>
#include <winrt/Windows.UI.Xaml.Media.h>
#include <winrt/Windows.Web.Http.h>
#include <winrt/Windows.Web.Http.Filters.h>
#include <winrt/Windows.Web.Http.Headers.h>
#include <winrt/Microsoft.Gaming.XboxGameBar.h>

#include <cmath>

using namespace winrt;
using namespace Windows::ApplicationModel::Activation;
using namespace Windows::Data::Json;
using namespace Windows::Foundation;
using namespace Windows::UI;
using namespace Windows::UI::Xaml;
using namespace Windows::UI::Xaml::Controls;
using namespace Windows::UI::Xaml::Media;
using namespace Windows::Web::Http;
using namespace Microsoft::Gaming::XboxGameBar;

namespace
{
    constexpr wchar_t API[] = L"http://127.0.0.1:47921/api/";

    Color Rgb(uint8_t r, uint8_t g, uint8_t b, uint8_t a = 255) { return Color{ a, r, g, b }; }
    Brush BrushOf(Color c) { return SolidColorBrush(c); }

    const Color Accent = Rgb(0x62, 0x7C, 0xFF);
    const Color Good = Rgb(0x54, 0xD6, 0xA4);
    const Color Warn = Rgb(0xF2, 0xB8, 0x4B);
    const Color Bad = Rgb(0xF2, 0x6D, 0x6D);
    const Color Muted = Rgb(0x9A, 0x9F, 0xA8);

    TextBlock Label(hstring const& text, double size = 14, Color color = Rgb(0xF0, 0xF2, 0xF8))
    {
        TextBlock block;
        block.Text(text);
        block.FontSize(size);
        block.Foreground(BrushOf(color));
        block.TextWrapping(TextWrapping::Wrap);
        return block;
    }

    hstring String(JsonObject const& obj, wchar_t const* key)
    {
        return obj.HasKey(key) && obj.GetNamedValue(key).ValueType() == JsonValueType::String ? obj.GetNamedString(key) : hstring{};
    }

    bool Bool(JsonObject const& obj, wchar_t const* key)
    {
        return obj.HasKey(key) && obj.GetNamedValue(key).ValueType() == JsonValueType::Boolean && obj.GetNamedBoolean(key);
    }
}

// The widget's content: status and controls.
struct WidgetView
{
    XboxGameBarWidget widget{ nullptr };
    Grid root;
    TextBlock dot = Label(L"●", 14, Muted);
    TextBlock controller = Label(L"Connecting to DualSense Audio…");
    TextBlock output = Label(L"", 13, Muted);
    TextBlock error = Label(L"", 12, Bad);
    ToggleSwitch streaming;
    ComboBox route;
    Slider volume;
    TextBlock volumeText = Label(L"", 13, Muted);
    Button start;
    StackPanel controls;
    StackPanel panel;
    HttpClient http{ nullptr };
    DispatcherTimer timer;
    bool updating = false;
    bool busy = false;
    hstring sentVolume;
    double fittedHeight = 0;

    void Build()
    {
        Filters::HttpBaseProtocolFilter filter;
        filter.CacheControl().ReadBehavior(Filters::HttpCacheReadBehavior::NoCache);
        http = HttpClient(filter);
        http.DefaultRequestHeaders().Append(L"X-DualSound", L"1");

        root.Padding(ThicknessHelper::FromUniformLength(14));
        root.RequestedTheme(ElementTheme::Dark);
        ApplyOpacity();

        panel.Spacing(10);

        StackPanel title;
        title.Orientation(Orientation::Horizontal);
        title.Spacing(8);
        auto name = Label(L"DualSound", 18);
        name.FontWeight(Windows::UI::Text::FontWeights::SemiBold());
        dot.VerticalAlignment(VerticalAlignment::Center);
        title.Children().Append(dot);
        title.Children().Append(name);
        panel.Children().Append(title);

        panel.Children().Append(controller);
        panel.Children().Append(output);
        error.Visibility(Visibility::Collapsed);
        panel.Children().Append(error);

        start.Content(box_value(L"Start DualSense Audio"));
        start.Visibility(Visibility::Collapsed);
        start.Click([this](auto&&, auto&&) { LaunchApp(); });
        panel.Children().Append(start);

        controls.Spacing(10);
        streaming.Header(box_value(L"Stream audio to the controller"));
        streaming.OnContent(box_value(L"On"));
        streaming.OffContent(box_value(L"Off"));
        streaming.Toggled([this](auto&&, auto&&) {
            if (!updating) Send(streaming.IsOn() ? L"streaming=on" : L"streaming=off");
        });
        controls.Children().Append(streaming);

        route.Header(box_value(L"Play on"));
        route.HorizontalAlignment(HorizontalAlignment::Stretch);
        for (auto label : { L"Auto (headset jack when plugged in)", L"Controller speaker", L"Headset jack" })
        {
            route.Items().Append(box_value(label));
        }
        route.SelectionChanged([this](auto&&, auto&&) {
            static wchar_t const* names[] = { L"auto", L"speaker", L"headset" };
            int i = route.SelectedIndex();
            if (!updating && i >= 0 && i < 3) Send(hstring(L"route=") + names[i]);
        });
        controls.Children().Append(route);

        Grid volumeHeader;
        auto volumeLabel = Label(L"Volume", 14);
        volumeText.HorizontalAlignment(HorizontalAlignment::Right);
        volumeHeader.Children().Append(volumeLabel);
        volumeHeader.Children().Append(volumeText);
        controls.Children().Append(volumeHeader);
        volume.Minimum(0);
        volume.Maximum(127);
        volume.StepFrequency(1);
        volume.IsThumbToolTipEnabled(false);
        volume.ValueChanged([this](auto&&, auto&&) {
            ShowVolume();
            if (updating) return;
            hstring value = to_hstring(static_cast<int>(volume.Value()));
            if (value != sentVolume)
            {
                sentVolume = value;
                Send(L"volume=" + value);
            }
        });
        controls.Children().Append(volume);
        controls.Visibility(Visibility::Collapsed);
        panel.Children().Append(controls);

        ScrollViewer scroll;
        scroll.Content(panel);
        scroll.VerticalScrollBarVisibility(ScrollBarVisibility::Auto);

        root.Children().Append(scroll);
        // Size the Game Bar window to the content once it is laid out, so there is no
        // empty space below the panel.
        root.SizeChanged([this](auto&&, auto&&) { FitHeight(); });

        timer.Interval(std::chrono::milliseconds(1000));
        timer.Tick([this](auto&&, auto&&) { Refresh(); });
        timer.Start();
        Refresh();
    }

    // Asks Game Bar for a window just tall enough for the panel. It asks again
    // only when the content's height changes (controls shown or hidden, longer text), not
    // on every refresh.
    fire_and_forget FitHeight()
    {
        if (!widget) co_return;
        double width = root.ActualWidth();
        if (width <= 0) co_return;
        auto pad = root.Padding();
        float inner = static_cast<float>(width - pad.Left - pad.Right);
        panel.Measure(Size(inner, INFINITY));
        double height = std::ceil(pad.Top + panel.DesiredSize().Height + pad.Bottom);
        if (std::abs(height - fittedHeight) < 2) co_return;
        fittedHeight = height;
        co_await widget.TryResizeWindowAsync(Size(static_cast<float>(width), static_cast<float>(height)));
    }

    void FitLater()
    {
        root.Dispatcher().RunAsync(Core::CoreDispatcherPriority::Low, [this] { FitHeight(); });
    }

    void ApplyOpacity()
    {
        double opacity = widget ? widget.RequestedOpacity() : 1.0;
        root.Background(BrushOf(Rgb(0x14, 0x17, 0x22, static_cast<uint8_t>(255 * opacity))));
    }

    void ShowVolume()
    {
        int percent = static_cast<int>((volume.Value() * 100 + 63) / 127);
        volumeText.Text(to_hstring(percent) + L"%");
    }

    fire_and_forget LaunchApp()
    {
        Uri uri(L"dualsound:start");
        if (widget) co_await widget.LaunchUriAsync(uri);
        else co_await Windows::System::Launcher::LaunchUriAsync(uri);
    }

    fire_and_forget Refresh()
    {
        if (busy) co_return;
        busy = true;
        try
        {
            hstring body = co_await http.GetStringAsync(Uri(hstring(API) + L"status"));
            Show(JsonObject::Parse(body));
        }
        catch (...)
        {
            ShowOffline();
        }
        busy = false;
    }

    fire_and_forget Send(hstring query)
    {
        try
        {
            auto response = co_await http.PostAsync(Uri(hstring(API) + L"set?" + query), HttpStringContent(L""));
            hstring body = co_await response.Content().ReadAsStringAsync();
            if (response.IsSuccessStatusCode()) Show(JsonObject::Parse(body));
        }
        catch (...)
        {
            ShowOffline();
        }
    }

    void ShowOffline()
    {
        dot.Foreground(BrushOf(Muted));
        controller.Text(L"DualSense Audio is not running.");
        output.Text(L"Start it to send game audio to your controller.");
        error.Visibility(Visibility::Collapsed);
        start.Visibility(Visibility::Visible);
        controls.Visibility(Visibility::Collapsed);
        FitLater();
    }

    void Show(JsonObject const& status)
    {
        updating = true;
        start.Visibility(Visibility::Collapsed);
        controls.Visibility(Visibility::Visible);

        bool streamingNow = Bool(status, L"streaming");
        auto pad = status.GetNamedValue(L"controller");
        if (pad.ValueType() == JsonValueType::Object)
        {
            auto c = pad.GetObject();
            bool bluetooth = Bool(c, L"bluetooth");
            hstring text = String(c, L"name");
            if (!bluetooth) text = text + L" on USB – Windows plays its audio itself";
            else if (Bool(c, L"headset")) text = text + L"  ·  headset plugged in";
            controller.Text(text);
            dot.Foreground(BrushOf(bluetooth ? Good : Warn));
        }
        else
        {
            controller.Text(L"No controller – pair a DualSense or DualShock 4 over Bluetooth");
            dot.Foreground(BrushOf(Bad));
        }

        auto settings = status.GetNamedObject(L"settings");
        if (streamingNow)
        {
            hstring where = String(status, L"output") == L"headset" ? L"headset jack" : L"controller speaker";
            output.Text(L"▶  " + String(status, L"source") + L"  →  " + where);
            output.Foreground(BrushOf(Accent));
        }
        else
        {
            output.Text(Bool(settings, L"streaming") ? L"Waiting for the controller" : L"Audio off");
            output.Foreground(BrushOf(Bool(settings, L"streaming") ? Warn : Muted));
        }

        hstring err = String(status, L"error");
        error.Text(err);
        error.Visibility(err.empty() ? Visibility::Collapsed : Visibility::Visible);

        streaming.IsOn(Bool(settings, L"streaming"));
        hstring r = String(settings, L"route");
        route.SelectedIndex(r == L"speaker" ? 1 : r == L"headset" ? 2 : 0);
        double v = settings.GetNamedNumber(L"volume", 100);
        // Do not fight the user while they drag the slider.
        if (volume.FocusState() == FocusState::Unfocused) volume.Value(v);
        ShowVolume();
        updating = false;
        FitLater();
    }
};

struct App : ApplicationT<App>
{
    std::unique_ptr<WidgetView> view;
    event_token opacityToken{};

    void OnLaunched(LaunchActivatedEventArgs const&)
    {
        // Started from the Start menu rather than Game Bar: show the same panel in a window.
        if (!view) Show(nullptr);
    }

    void OnActivated(IActivatedEventArgs const& args)
    {
        if (args.Kind() != ActivationKind::Protocol) return;
        auto widgetArgs = args.try_as<XboxGameBarWidgetActivatedEventArgs>();
        if (!widgetArgs || !widgetArgs.IsLaunchActivation()) return;
        Show(widgetArgs);
    }

    void Show(XboxGameBarWidgetActivatedEventArgs const& widgetArgs)
    {
        Frame frame;
        Window::Current().Content(frame);
        view = std::make_unique<WidgetView>();
        if (widgetArgs)
        {
            view->widget = XboxGameBarWidget(widgetArgs, Window::Current().CoreWindow(), frame);
            view->widget.RequestedOpacityChanged([this](auto&&, auto&&) {
                Window::Current().Dispatcher().RunAsync(Core::CoreDispatcherPriority::Normal, [this] {
                    if (view) view->ApplyOpacity();
                });
            });
        }
        view->Build();
        frame.Content(view->root);
        Window::Current().Closed([this](auto&&, auto&&) {
            if (view) view->timer.Stop();
            view.reset();
        });
        Window::Current().Activate();
    }
};

// The compiler never mangles wWinMain; the parameters are HINSTANCE, HINSTANCE, PWSTR, int.
int __stdcall wWinMain(void*, void*, wchar_t*, int)
{
    Application::Start([](auto&&) { make<App>(); });
    return 0;
}
