//! Generated code must not depend on caller scope: components named like generated
//! locals (`app`, `bus`), shadowed `Some`/`None`, raw-identifier function names,
//! functions named like the generated `handle` params (`event`, `bus`), and user
//! types named like generated structs (`Handler`, `Registrar`).

mod shadowed {
    use jaeb::{EventBus, HandlerResult};
    use summer::extractor::Component;
    use summer_jaeb::event_listener;

    #[allow(dead_code)]
    enum S {
        Some(u8),
        None,
    }
    #[allow(unused_imports)]
    use S::*;

    #[derive(Clone)]
    pub struct MyEvent;

    #[derive(Clone)]
    pub struct Db;

    #[derive(Clone)]
    pub struct Cache;

    #[event_listener]
    async fn on_event(event: &MyEvent, Component(bus): Component<Db>, Component(app): Component<Cache>) -> HandlerResult {
        let _ = (event, bus, app);
        Ok(())
    }

    #[event_listener(name = "")]
    fn on_event_sync(event: &MyEvent, Component(app): Component<Cache>, real_bus: &EventBus, Component(bus): Component<Db>) -> HandlerResult {
        let _ = (event, app, real_bus, bus);
        Ok(())
    }

    #[event_listener]
    fn r#type(event: &MyEvent) -> HandlerResult {
        let _ = event;
        Ok(())
    }
}

mod generated_names {
    use jaeb::{EventBus, HandlerResult};
    use summer::extractor::Component;
    use summer_jaeb::event_listener;

    #[derive(Clone)]
    pub struct Handler;

    #[derive(Clone)]
    pub struct Registrar;

    #[event_listener]
    fn event(e: &Handler) -> HandlerResult {
        let _ = e;
        Ok(())
    }

    #[event_listener]
    async fn bus(e: &Handler, b: &EventBus, Component(r): Component<Registrar>) -> HandlerResult {
        let _ = (e, b, r);
        Ok(())
    }
}

fn main() {}
