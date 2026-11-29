use crate::events::WorkerError;
use opentelemetry::trace::TracerProvider;
use opentelemetry_sdk::{Resource, trace::SdkTracerProvider};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

pub struct Telemetry(Option<SdkTracerProvider>);

impl Telemetry {
    pub fn init() -> Result<Self, WorkerError> {
        let provider = if std::env::var_os("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT").is_some()
            || std::env::var_os("OTEL_EXPORTER_OTLP_ENDPOINT").is_some()
        {
            let exporter = opentelemetry_otlp::SpanExporter::builder()
                .with_http()
                .build()?;
            Some(
                SdkTracerProvider::builder()
                    .with_resource(Resource::builder().with_service_name("railway-api").build())
                    .with_batch_exporter(exporter)
                    .build(),
            )
        } else {
            None
        };
        let spans = provider
            .as_ref()
            .map(|p| tracing_opentelemetry::layer().with_tracer(p.tracer("railway")));
        let filter =
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "railway_api=info".into());
        tracing_subscriber::registry()
            .with(filter)
            .with(spans)
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_writer(std::io::stderr),
            )
            .init();
        Ok(Self(provider))
    }
}
impl Drop for Telemetry {
    fn drop(&mut self) {
        if let Some(provider) = self.0.take() {
            let _ = provider.shutdown();
        }
    }
}
